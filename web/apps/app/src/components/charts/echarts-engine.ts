// The only module that imports ECharts' runtime. Charts load it with a dynamic import, so the
// engine lands in its own chunk and the main bundle carries none of it.
import type { TooltipComponentPositionCallback } from "echarts";
import { BarChart, LineChart } from "echarts/charts";
import {
  GridComponent,
  MarkAreaComponent,
  MarkLineComponent,
  TitleComponent,
  TooltipComponent,
} from "echarts/components";
import { connect, init, use } from "echarts/core";
import { LabelLayout } from "echarts/features";
import { CanvasRenderer } from "echarts/renderers";
import {
  anchorKeyboardCard,
  clearTimeCursor,
  getTimeCursor,
  onTimeCursor,
  onTimeCursorReset,
  setTimeCursor,
} from "#/lib/time-cursor";
import { crosshairGroup } from "./crosshair-group";
import type { GroupedChart } from "./crosshair-group";
import { timeAxisSpan, timeTickValues } from "./options";
import type { ChartOption } from "./options";

use([
  BarChart,
  LineChart,
  GridComponent,
  MarkAreaComponent,
  MarkLineComponent,
  TitleComponent,
  TooltipComponent,
  LabelLayout,
  CanvasRenderer,
]);

// Every time chart on the page joins one group, so hovering one moves the crosshair on all. Time
// axes relay the hovered time, not a pixel or an index, so charts of different ranges stay true.
const TIME_GROUP = "scry-time";
connect(TIME_GROUP);
// Connecting syncs the tooltip too; only the chart under the pointer shows its box.
const timeCharts = crosshairGroup();
// The shared cursor's source names for the charts, which relay it among themselves already.
const CHART_SOURCE = "echarts";

/** A mounted chart: replace its options, or dispose of it and its resize observer. */
export interface ChartHandle {
  readonly setOption: (option: ChartOption) => void;
  /** Shows the tooltip at a point of the first series, as a hover would, for a keyboard. */
  readonly showTipAt: (dataIndex: number, timeMs: number | null) => void;
  readonly hideTip: () => void;
  readonly dispose: () => void;
}

/** Leave room around the mark, keeping the card on screen when neither side can fit it. */
function cardStart(point: number, size: number, limit: number): number {
  const near = point + 12;
  const far = point - size - 12;
  if (near + size <= limit - 8) return near;
  if (far >= 8) return far;
  return Math.max(8, Math.min(point - size / 2, limit - size - 8));
}

/** Mounts a canvas chart in `element` that follows the element's size. */
export function mountChart(
  element: HTMLElement,
  { isTimeChart }: { isTimeChart: boolean },
): ChartHandle {
  const chart = init(element, null, { renderer: "canvas" });
  // Changing showContent repaints the whole canvas. HTML cards can return no content
  // instead. Clear the cached bucket on handoff so the same time on a second plot gets
  // a fresh card. The query editor draws its tooltip on the canvas and needs the option.
  let hasHtmlCard = false;
  const member: GroupedChart = {
    setOption: (option) => {
      if (hasHtmlCard) chart.dispatchAction({ type: "hideTip" }, { silent: true });
      else chart.setOption(option);
    },
  };
  // On a tap after scrolling, the engine can apply the scroll offset twice when translating
  // from the canvas to the body. Keep the card in viewport coordinates for every input.
  const position: TooltipComponentPositionCallback = ([x, y], _params, card, _rect, size) => {
    if (card instanceof HTMLElement && size.contentSize[0] > 0) {
      const { left, top } = element.getBoundingClientRect();
      const [width, height] = size.contentSize;
      const start = cardStart(left + x, width, document.body.clientWidth);
      const offset = cardStart(top + y, height, document.documentElement.clientHeight);
      card.style.setProperty("translate", `${Math.round(start)}px ${Math.round(offset)}px`);
    }
    return [0, 0];
  };
  function withCard(option: ChartOption): ChartOption | null {
    const tip = option.tooltip;
    if (tip === undefined || Array.isArray(tip) || tip.appendTo !== "body") return null;
    const format = tip.formatter;
    if (typeof format !== "function") return null;
    return {
      ...option,
      tooltip: {
        ...tip,
        position,
        formatter: (params, ticket) =>
          !isTimeChart || timeCharts.isHovered(member) ? format(params, ticket) : "",
      },
    };
  }
  let isPointerOver = false;
  const handleEnter = () => {
    isPointerOver = true;
    timeCharts.hover(member);
  };
  const handleNextPress = (event: PointerEvent) => {
    if (timeCharts.isHovered(member) && !event.composedPath().includes(element))
      clearTimeCursor({ source: CHART_SOURCE });
  };
  const handleLeave = (event: PointerEvent) => {
    isPointerOver = false;
    // Lifting a finger leaves the canvas without necessarily focusing it. Dismiss
    // the reading on the next outside press, before another chart opens its own.
    if (event.pointerType === "touch")
      document.addEventListener("pointerdown", handleNextPress, { capture: true, once: true });
    else setTimeCursor(null, CHART_SOURCE);
  };
  // Use the bucket's time even across gaps. A missing value has no y coordinate for showTip.
  function showTime(timeMs: number, { silent = false } = {}) {
    const x: unknown = chart.convertToPixel({ xAxisIndex: 0 }, timeMs);
    if (typeof x !== "number" || Number.isNaN(x)) return;
    chart.dispatchAction(
      {
        type: "updateAxisPointer",
        currTrigger: "mousemove",
        x,
        y: chart.getHeight() / 2,
      },
      { silent },
    );
    chart.getZr().flush();
  }
  // A tooltip and its axis highlight are separate. Clear both without echoing the action
  // to linked charts that already received the same reset.
  let isCardOpen = false;
  function clearPointer() {
    isCardOpen = false;
    chart.dispatchAction({ type: "updateAxisPointer", currTrigger: "leave" }, { silent: true });
    chart.dispatchAction({ type: "hideTip" }, { silent: true });
    chart.getZr().flush();
  }
  let stopCursor: () => void;
  let visibility: IntersectionObserver | undefined;
  if (isTimeChart) {
    chart.group = TIME_GROUP;
    timeCharts.add(member);
    // A long page can have many mounted plots. Off-screen plots need no pointer updates
    // while scrolling clears the cursor.
    visibility = new IntersectionObserver((entries) => {
      const isVisible = entries.at(-1)?.isIntersecting === true;
      chart.group = isVisible ? TIME_GROUP : "";
    });
    visibility.observe(element);
    // Before the first move, so the box never flashes on the chart the pointer left.
    element.addEventListener("pointerenter", handleEnter);
    // The pointer may already be inside when the engine finishes loading. Claim the
    // first move before the canvas handles it, even if the figure missed pointerenter.
    element.addEventListener("pointermove", handleEnter, true);
    element.addEventListener("pointerleave", handleLeave);
    // The hovered time goes to the page's shared cursor, so the ruler and every timeline show it.
    chart.on("updateAxisPointer", (event: unknown) => {
      if (!isPointerOver) return;
      const value = axisPointerValue(event);
      if (value !== null) setTimeCursor(value, CHART_SOURCE);
    });
    let isShowing = false;
    stopCursor = onTimeCursor((cursor) => {
      // A cleared cursor drops every linked chart's pointer and tooltip, including those a chart
      // drew through the engine's own connection, so none is left stuck after a fast exit.
      if (cursor === null) {
        clearPointer();
        isShowing = false;
        return;
      }
      if (cursor.source === CHART_SOURCE || chart.group !== TIME_GROUP) return;
      // A track can reclaim the cursor without a blank frame between the two hovers.
      timeCharts.hoverNone();
      if (span === null || cursor.timeMs < span.minMs || cursor.timeMs > span.maxMs) {
        if (isShowing) clearPointer();
        isShowing = false;
        return;
      }
      isShowing = true;
      showTime(cursor.timeMs, { silent: true });
    });
  } else {
    // A category chart can have a tooltip open even when the shared time cursor is null.
    // Keep ordinary scrolling cheap when there is no card to dismiss.
    chart.on("showTip", () => {
      isCardOpen = true;
    });
    chart.on("hideTip", () => {
      isCardOpen = false;
    });
    stopCursor = onTimeCursorReset(() => {
      if (isCardOpen) clearPointer();
    });
  }
  // The time axis's ticks depend on the chart's width, which only the mounted chart knows.
  let span: ReturnType<typeof timeAxisSpan> = null;
  const fitTimeTicks = () => {
    if (span === null) return;
    const ticks = timeTickValues(span.minMs, span.maxMs, chart.getWidth());
    // Lazy, so a new option and its ticks draw in one frame.
    chart.setOption(
      { xAxis: { axisLabel: { customValues: ticks }, axisTick: { customValues: ticks } } },
      { lazyUpdate: true },
    );
  };
  // At most one resize a frame, however often the observer fires while a window drags.
  let frame = 0;
  let restoreFrame = 0;
  const observer = new ResizeObserver(() => {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(() => {
      // The first observation usually reports the size ECharts just drew at. Resizing then
      // would repaint the same canvas and fit every time tick a second time.
      if (element.clientWidth === chart.getWidth() && element.clientHeight === chart.getHeight())
        return;
      chart.resize();
      fitTimeTicks();
    });
  });
  observer.observe(element);
  return {
    setOption: (option) => {
      span = isTimeChart ? timeAxisSpan(option) : null;
      const positioned = withCard(option);
      hasHtmlCard = positioned !== null;
      chart.setOption(positioned ?? option, { notMerge: true, lazyUpdate: true });
      fitTimeTicks();
      if (isTimeChart && !hasHtmlCard) timeCharts.restore(member);
      // Crossing from a legend into the plot clears the highlight. That redraw replaces the
      // tooltip the pointer just opened. Restore it even if the pointer has come to rest.
      cancelAnimationFrame(restoreFrame);
      // A tap or a keyboard inspection owns the cursor without a pointer over the plot.
      if (timeCharts.isHovered(member)) {
        restoreFrame = requestAnimationFrame(() => {
          const cursor = getTimeCursor();
          if (timeCharts.isHovered(member) && cursor?.source === CHART_SOURCE)
            showTime(cursor.timeMs);
        });
      }
    },
    showTipAt: (dataIndex, timeMs) => {
      anchorKeyboardCard();
      if (timeMs !== null) {
        timeCharts.hover(member);
        showTime(timeMs);
        setTimeCursor(timeMs, CHART_SOURCE);
      } else {
        chart.dispatchAction({ type: "showTip", seriesIndex: 0, dataIndex });
      }
    },
    hideTip: () => {
      // A tap can enter the next plot before this one loses focus. Only the current
      // owner can dismiss the group's crosshair.
      if (!isTimeChart) clearPointer();
      else if (timeCharts.isHovered(member)) clearTimeCursor({ source: CHART_SOURCE });
      else chart.dispatchAction({ type: "hideTip" }, { silent: true });
    },
    dispose: () => {
      cancelAnimationFrame(frame);
      cancelAnimationFrame(restoreFrame);
      observer.disconnect();
      visibility?.disconnect();
      element.removeEventListener("pointerenter", handleEnter);
      element.removeEventListener("pointermove", handleEnter, true);
      element.removeEventListener("pointerleave", handleLeave);
      document.removeEventListener("pointerdown", handleNextPress, true);
      stopCursor();
      timeCharts.remove(member);
      chart.dispose();
    },
  };
}

/** The time an `updateAxisPointer` event names on its first axis, or null. */
function axisPointerValue(event: unknown): number | null {
  if (typeof event !== "object" || event === null || !("axesInfo" in event)) return null;
  const { axesInfo } = event;
  if (!Array.isArray(axesInfo)) return null;
  const first: unknown = axesInfo[0];
  if (typeof first !== "object" || first === null || !("value" in first)) return null;
  return typeof first.value === "number" ? first.value : null;
}
