import { cn } from "cn";
import { formatPercent, formatPoints } from "#/components/charts/format";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { TruncatedText } from "#/components/ui/truncated-text";
import type { PositionStyle, SpanStyle, WidthStyle } from "#/lib/css-var-style";
import { PACE_FILL, clampPercent } from "./quota-data";
import type { PaceState, WindowMeter } from "./quota-data";

interface UsedMeterProps {
  name: string;
  meter: WindowMeter;
  share: NonNullable<WindowMeter["share"]>;
  state: PaceState | null;
}

/**
 * A window's used share as a thin meter with a tick at even pace and the projection to the reset
 * faint after it, then the share; the meter reads itself on hover.
 */
export function UsedMeter({ name, meter, share, state }: UsedMeterProps) {
  const used = share.usedPercent;
  const valueText = [
    `${formatPercent(used)} used`,
    meter.pacePercent === null ? null : `${formatPercent(meter.pacePercent)} of the window elapsed`,
    state,
    share.projectedPercent > used
      ? `${formatPercent(share.projectedPercent)} at reset, projected`
      : null,
  ]
    .filter((part) => part !== null)
    .join(", ");
  const projection: SpanStyle = {
    "--x": `${String(clampPercent(used))}%`,
    "--w": `${String(clampPercent(share.projectedPercent) - clampPercent(used))}%`,
  };
  const fill: WidthStyle = { "--w": `${String(clampPercent(used))}%` };
  const pace: PositionStyle = { "--x": `${String(clampPercent(meter.pacePercent ?? 0))}%` };
  return (
    <span className="flex items-center gap-2">
      {/* The meter reads itself on hover: used, even pace and the projection to the reset. */}
      <TruncatedText
        render={
          <span
            // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- a <meter> draws its own bar and can't hold the projection and pace marks laid over this one
            role="meter"
            aria-label={name}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={clampPercent(used)}
            aria-valuetext={valueText}
          />
        }
        className="relative h-2 flex-1 overflow-visible bg-bg-3"
        tip={
          <>
            <CardTitle>{name}</CardTitle>
            <CardRow name="Used">{formatPercent(used)}</CardRow>
            {meter.pacePercent !== null && (
              <>
                <CardRow name="Window elapsed, the tick">
                  {formatPercent(meter.pacePercent)}
                </CardRow>
                <CardRow name="Against even pace">
                  {used >= meter.pacePercent
                    ? `${formatPoints(used - meter.pacePercent)} over`
                    : `${formatPoints(meter.pacePercent - used)} under`}
                </CardRow>
              </>
            )}
            {share.projectedPercent > used && (
              <CardRow name="At reset, projected">{formatPercent(share.projectedPercent)}</CardRow>
            )}
          </>
        }
      >
        {share.projectedPercent > used && (
          <span
            aria-hidden="true"
            className="absolute inset-y-0 left-(--x) w-(--w) bg-muted-foreground/25"
            style={projection}
          />
        )}
        <span
          aria-hidden="true"
          className={cn("absolute inset-y-0 left-0 w-(--w)", PACE_FILL[state ?? "within pace"])}
          style={fill}
        />
        {meter.pacePercent !== null && (
          <span
            aria-hidden="true"
            className="absolute -inset-y-1 left-(--x) w-px bg-foreground"
            style={pace}
          />
        )}
      </TruncatedText>
      <span className="w-10 shrink-0 text-right text-foreground tabular-nums">
        {formatPercent(used)}
      </span>
    </span>
  );
}
