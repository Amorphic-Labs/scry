import { Link } from "@tanstack/react-router";
import { NO_VALUE } from "#/components/charts/format";
import { Skeleton } from "#/components/ui/skeleton";
import { Status } from "#/components/ui/status";
import type { StatusLevel } from "#/components/ui/status";
import { PIPELINE_TABS } from "./pipeline-queries";
import type { PipelineTab } from "./pipeline-queries";

/**
 * A tab's state in the bar: loading; unknown, with no reading to judge; or its level and the one
 * figure that sets it, such as "ClickHouse 93.0%".
 */
export type TabSummary =
  | { readonly status: "pending" }
  | { readonly status: "unknown" }
  | { readonly status: "known"; readonly level: StatusLevel; readonly figure: string };

/** Each tab's name in the bar. */
const TAB_NAMES = {
  sources: "Sources",
  records: "Records",
  replays: "Replays",
  self: "scry itself",
} as const satisfies Record<PipelineTab, string>;

/**
 * The tab the page opens with no tab in its URL: the first with a problem, else the first. A tab
 * after one still loading waits for it, so the page never opens one tab and then jumps back.
 */
export function defaultTab(summaries: Readonly<Record<PipelineTab, TabSummary>>): PipelineTab {
  for (const tab of PIPELINE_TABS) {
    const summary = summaries[tab];
    if (summary.status === "pending") break;
    if (summary.status === "known" && summary.level !== "healthy") return tab;
  }
  return PIPELINE_TABS[0];
}

function TabFigure({ summary }: { summary: TabSummary }) {
  switch (summary.status) {
    case "pending":
      return <Skeleton className="h-3 w-20" />;
    case "unknown":
      return <span className="text-muted-foreground">{NO_VALUE}</span>;
    case "known":
      return <Status level={summary.level} label={summary.figure} />;
    default: {
      const unknown: never = summary;
      throw new Error(`cannot render tab summary ${JSON.stringify(unknown)}`);
    }
  }
}

interface PipelineTabBarProps {
  /** The open tab, which the bar marks. */
  current: PipelineTab;
  summaries: Readonly<Record<PipelineTab, TabSummary>>;
}

/**
 * The page's tabs as links that set the URL's `tab` and close a source's panel, each with its
 * name, its state and the figure that sets it, so the bar also summarizes the page; each reserves space
 * for its reading. The open one is underlined. Where the tabs don't fit, the bar scrolls sideways.
 */
export function PipelineTabBar({ current, summaries }: PipelineTabBarProps) {
  return (
    <nav
      aria-label="Pipeline health tabs"
      className="sticky top-top-bar z-5 flex scrollbar-none gap-1.5 overflow-x-auto bg-title-row max-[760px]:scroll-fade-end"
    >
      {PIPELINE_TABS.map((tab) => (
        <Link
          key={tab}
          from="/settings/pipeline/"
          to="."
          search={(previous) => ({ ...previous, tab, source: undefined })}
          aria-current={tab === current ? "page" : undefined}
          className="group relative flex h-11 shrink-0 items-center gap-2 px-5 text-sm whitespace-nowrap hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring aria-[current=page]:after:absolute aria-[current=page]:after:inset-x-5 aria-[current=page]:after:bottom-0 aria-[current=page]:after:h-0.5 aria-[current=page]:after:rounded-t-xs aria-[current=page]:after:bg-foreground max-sm:px-3 max-sm:aria-[current=page]:after:inset-x-3"
        >
          <span className="text-muted-foreground group-hover:text-foreground group-aria-[current=page]:font-medium group-aria-[current=page]:text-foreground">
            {TAB_NAMES[tab]}
          </span>
          <span className="min-w-24 text-xs tabular-nums">
            <TabFigure summary={summaries[tab]} />
          </span>
        </Link>
      ))}
    </nav>
  );
}
