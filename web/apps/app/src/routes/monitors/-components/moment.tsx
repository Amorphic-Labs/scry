import { formatAxisMoment } from "#/components/charts/format";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { DAY_MS } from "#/lib/time-range";

/** A timestamp in the same form the charts use, with the exact instant on hover. */
export function Moment({ value }: { value: string }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<time dateTime={value} className="text-xs" />}>
        {formatAxisMoment(Date.parse(value), 7 * DAY_MS)}
      </TooltipTrigger>
      <TooltipContent>{value}</TooltipContent>
    </Tooltip>
  );
}
