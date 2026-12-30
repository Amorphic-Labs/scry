import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { useHasShown } from "#/lib/has-shown";
import { useMetricRead } from "#/lib/metric-reads";
import type { ReadAt } from "#/lib/metric-reads";
import { failureOf, panelState } from "#/lib/refresh-failure";
import type { TimeWindow } from "#/lib/time-range";
import { ServerToolTable } from "./server-tool-table";
import { serverToolOptions } from "./tool-page-queries";
import { serverToolRows } from "./tool-page-rows";

interface ServerToolsPanelProps {
  timeWindow: TimeWindow;
  at: ReadAt;
  serverName: string;
  isPageStale: boolean;
}

/** The tools of the MCP server `serverName` that were called, read once the panel shows. */
export function ServerToolsPanel({
  timeWindow,
  at,
  serverName,
  isPageStale,
}: ServerToolsPanelProps) {
  const [ref, hasShown] = useHasShown();
  const reads = serverToolOptions(timeWindow, at, serverName);
  const queries = {
    current: useMetricRead(reads.current, { enabled: hasShown }),
    trend: useMetricRead(reads.trend, { enabled: hasShown }),
    context: useMetricRead(reads.context, { enabled: hasShown }),
    contextCost: useMetricRead(reads.contextCost, { enabled: hasShown }),
    attributed: useMetricRead(reads.attributed, { enabled: hasShown }),
    waits: useMetricRead(reads.waits, { enabled: hasShown }),
  };
  const current = queries.current.data?.data;
  const trend = queries.trend.data?.data;
  const isPending = current === undefined || trend === undefined;
  return (
    <Panel
      ref={ref}
      title="Tools"
      info={
        <InfoTip label="About the tools">
          The tools called on {serverName}. Claude Code reports the attributed spend.
        </InfoTip>
      }
      body="flush"
      // A query that never ran is pending, not failed, so every query counts.
      state={panelState(failureOf(Object.values(queries)), { isPageStale })}
    >
      <ServerToolTable
        rows={
          isPending
            ? []
            : serverToolRows({
                current,
                trend,
                context: queries.context.data?.data,
                contextCost: queries.contextCost.data?.data,
                attributed: queries.attributed.data?.data,
                waits: queries.waits.data?.data,
                server: serverName,
              })
        }
        isPending={isPending}
      />
    </Panel>
  );
}
