/** A chart in a crosshair group, as far as the group touches it: its tooltip box. */
export interface GroupedChart {
  readonly setOption: (option: { tooltip: { showContent: boolean } }) => void;
}

/** The time charts on a page, which share one crosshair and show one tooltip box between them. */
export interface CrosshairGroup {
  readonly add: (chart: GroupedChart) => void;
  readonly remove: (chart: GroupedChart) => void;
  /** Shows the tooltip box on `chart` alone; the others keep only the crosshair. */
  readonly hover: (chart: GroupedChart) => void;
  readonly isHovered: (chart: GroupedChart) => boolean;
  /** Hides `chart`'s box again after new options reset it, unless `chart` is the hovered one. */
  readonly restore: (chart: GroupedChart) => void;
  /** Hides every box, for a crosshair another timeline on the page drives. */
  readonly hoverNone: () => void;
}

/**
 * A group whose charts all draw the hovered time's crosshair, while only the hovered chart shows
 * its tooltip box, so a second box never covers another chart's figures.
 */
export function crosshairGroup(): CrosshairGroup {
  // An option update redraws the whole canvas. On a pointer crossing only the two
  // charts exchanging the tooltip need an update. A new chart starts with its box enabled.
  const enabled = new Set<GroupedChart>();
  let hovered: GroupedChart | null = null;
  function hide(chart: GroupedChart): void {
    chart.setOption({ tooltip: { showContent: false } });
    enabled.delete(chart);
  }
  return {
    add: (chart) => {
      if (hovered === null) enabled.add(chart);
      else hide(chart);
    },
    remove: (chart) => {
      enabled.delete(chart);
      if (hovered === chart) hovered = null;
    },
    hover: (chart) => {
      if (hovered === chart) return;
      hovered = chart;
      for (const member of enabled) {
        if (member !== chart) hide(member);
      }
      if (!enabled.has(chart)) {
        chart.setOption({ tooltip: { showContent: true } });
        enabled.add(chart);
      }
    },
    isHovered: (chart) => hovered === chart,
    hoverNone: () => {
      hovered = null;
      for (const member of enabled) hide(member);
    },
    restore: (chart) => {
      if (hovered !== chart) hide(chart);
    },
  };
}
