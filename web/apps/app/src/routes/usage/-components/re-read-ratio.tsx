import type { UsageFigureOutput } from "@scry/api/model";
import { NO_VALUE, formatValue } from "#/components/charts/format";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { reReadRatio } from "./usage-data";

interface ReReadRatioPanelProps {
  /** The Tokens figure's answers with cache reads; undefined until the figures load. */
  tokens: UsageFigureOutput | undefined;
  /** The figures' panel state, which this panel shares. */
  state: PanelState;
  emptyMessage: string;
}

/** "14.25×", a ratio as the panel reads it. */
function timesText(value: number | null): string {
  return value === null ? NO_VALUE : `${formatValue(value, "multiple")}×`;
}

/**
 * Cache reads per new token over the range and per bucket: how many times each new token's
 * context was read back, which rises as sessions grow long without compacting. Its header figures
 * and short chart match Cache warmth's beside it.
 */
export function ReReadRatioPanel({ tokens, state, emptyMessage }: ReReadRatioPanelProps) {
  const ratio = tokens === undefined ? null : reReadRatio(tokens.current);
  const values = ratio?.chart.series[0]?.values ?? [];
  // A chart has at most a few hundred buckets, so spreading them into `Math.max` is safe.
  const read = values.filter((value) => value !== null);
  const highest = read.length === 0 ? null : Math.max(...read);
  return (
    <Panel
      title="Re-read ratio"
      sub="cache reads per new token"
      subWidth="wide"
      context={
        ratio !== null && (
          <span className="tabular-nums">
            <span className="text-foreground">{timesText(ratio.overall)}</span> overall · peak{" "}
            <span className="text-foreground">{timesText(highest)}</span>
          </span>
        )
      }
      body="padded"
      state={state}
    >
      <TimeSeriesChart
        state={ratio === null ? { status: "pending" } : { status: "success", data: ratio.chart }}
        label="Cache reads per new token over the range"
        emptyMessage={emptyMessage}
        unit="multiple"
        colorBy="accent"
        size="short"
        legend="none"
      />
    </Panel>
  );
}
