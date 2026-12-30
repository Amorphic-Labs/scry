import type { ReactNode } from "react";
import { Popover, PopoverContent, PopoverTrigger } from "#/components/ui/popover";
import type { MoneyKind } from "#/lib/billing";
import type { ChartUnit } from "./format";
import type { ColorBy } from "./palette";
import type { TimeSeriesData } from "./options";
import { TimeSeriesChart } from "./time-series-chart";

interface SparkPopoverProps {
  /** The figure's name, such as "Spent": the trigger's label and the chart's title. */
  label: string;
  /** The sparkline the trigger draws. */
  spark: ReactNode;
  /** The trend at a readable size: the same buckets, with times for the axis and hover. */
  data: TimeSeriesData;
  unit: ChartUnit;
  /** The kind of money a `usd` trend is, whose prefix its figures on hover carry. */
  moneyKind: MoneyKind | undefined;
  colorBy: ColorBy;
  /** A link to the page that shows the figure in full, such as "View in Usage". */
  link: ReactNode;
}

/**
 * A headline figure's sparkline that opens, on click, its trend as a chart with axes and values on
 * hover, and a link to the page that shows it in full (web/DESIGN.md "Charts").
 */
export function SparkPopover({
  label,
  spark,
  data,
  unit,
  moneyKind,
  colorBy,
  link,
}: SparkPopoverProps) {
  return (
    // Modal, so the press that closes it never also clicks what lies under it, such as a session.
    <Popover modal>
      <PopoverTrigger
        aria-label={`${label} trend`}
        variant="spark"
        className="relative flex size-full min-w-0 pointer-coarse:after:absolute pointer-coarse:after:inset-x-0 pointer-coarse:after:bottom-0 pointer-coarse:after:h-11"
      >
        {spark}
      </PopoverTrigger>
      <PopoverContent align="start" variant="flush" className="w-120 trend-popup">
        <div className="section-head">
          <h3 className="section-title">{label}</h3>
          <span className="ml-auto text-xs">{link}</span>
        </div>
        <div className="px-5 pt-3 pb-4">
          <TimeSeriesChart
            state={{ status: "success", data }}
            label={`${label} over the range`}
            emptyMessage={`No ${label.toLowerCase()} in the range`}
            unit={unit}
            moneyKind={moneyKind}
            colorBy={colorBy}
            size="short"
            legend="none"
          />
        </div>
      </PopoverContent>
    </Popover>
  );
}
