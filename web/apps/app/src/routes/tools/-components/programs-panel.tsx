import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { harnessName } from "#/lib/harness";
import type { Harness } from "#/lib/harness";
import { useHasShown } from "#/lib/has-shown";
import { useMetricRead } from "#/lib/metric-reads";
import type { ReadAt } from "#/lib/metric-reads";
import { failureOf, panelState } from "#/lib/refresh-failure";
import type { TimeWindow } from "#/lib/time-range";
import { ProgramTable } from "./program-table";
import { programOptions } from "./tool-page-queries";
import { exitCodesByProgram, programRows } from "./tool-page-rows";

interface ProgramsPanelProps {
  timeWindow: TimeWindow;
  at: ReadAt;
  /** The harnesses the page's tool ran in, whose shell tools ran the programs. */
  harnesses: readonly Harness[];
  toolName: string;
  isPageStale: boolean;
}

/**
 * Parsed programs of this shell tool, with their overlapping enclosing-call context measures,
 * read once the panel shows. Parsed structure does not prove execution.
 */
export function ProgramsPanel({
  timeWindow,
  at,
  harnesses,
  toolName,
  isPageStale,
}: ProgramsPanelProps) {
  const [ref, hasShown] = useHasShown();
  const reads = programOptions(timeWindow, at, harnesses, toolName);
  const queries = {
    current: useMetricRead(reads.current, { enabled: hasShown }),
    previous: useMetricRead(reads.previous, { enabled: hasShown }),
    trend: useMetricRead(reads.trend, { enabled: hasShown }),
    exitCodes: useMetricRead(reads.exitCodes, { enabled: hasShown }),
    context: useMetricRead(reads.context, { enabled: hasShown }),
    contextCost: useMetricRead(reads.contextCost, { enabled: hasShown }),
  };
  const current = queries.current.data?.data;
  const trend = queries.trend.data?.data;
  const previous = timeWindow.compare !== "off" ? queries.previous.data?.data : null;
  // A compared period still loading, or failed, leaves the table pending, not empty.
  const isPending = current === undefined || trend === undefined || previous === undefined;
  const names = harnesses.map((harness) => harnessName(harness)).join(" and ");
  return (
    <Panel
      ref={ref}
      title="Programs"
      info={
        <InfoTip label="About programs">
          Parsed from {toolName} commands in {names}. A call that runs several programs shares its
          context with each, so their context figures overlap and never add.
        </InfoTip>
      }
      body="flush"
      // A query that never ran is pending, not failed, so every query counts.
      state={panelState(failureOf(Object.values(queries)), { isPageStale })}
    >
      <ProgramTable
        rows={
          isPending
            ? []
            : programRows({
                current,
                previous,
                trend,
                context: queries.context.data?.data,
                contextCost: queries.contextCost.data?.data,
              })
        }
        exitCodes={
          queries.exitCodes.data === undefined
            ? new Map()
            : exitCodesByProgram(queries.exitCodes.data.data)
        }
        isPending={isPending}
      />
    </Panel>
  );
}
