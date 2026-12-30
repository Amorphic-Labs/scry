import { noop } from "@tanstack/react-query";
import type * as Engine from "./echarts-engine";

/** Keep the chart runtime in its own chunk, out of the shell and routes without charts. */
export function loadEngine(): Promise<typeof Engine> {
  return import("./echarts-engine");
}

/** Start the shared import in the browser and leave error handling to the canvas. */
export function prefetchChartEngine(): void {
  if (typeof document !== "undefined") void loadEngine().catch(noop);
}
