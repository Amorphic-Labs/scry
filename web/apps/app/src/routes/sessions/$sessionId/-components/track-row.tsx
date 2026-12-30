import { cn } from "cn";
import type { ReactNode } from "react";
import { TreeRow } from "#/components/ui/tree-row";
import { LABEL_COLUMN, LANE_COLUMN } from "./timeline-lane";
import { TruncatedText } from "#/components/ui/truncated-text";

interface TrackRowProps {
  icon: ReactNode;
  name: string;
  /** The track's figures, beside its name. */
  meta: string;
  /** The track's marks, on the time lane. */
  children: ReactNode;
  /** The lane's height: 44px for a chart, one 32px row for a row of marks. */
  height: "chart" | "marks";
}

/** One track over the waterfall: its icon, name and figures, then its marks on the time lane. */
export function TrackRow({ icon, name, meta, children, height }: TrackRowProps) {
  return (
    <div className={cn("flex border-t border-line text-xs", height === "chart" ? "h-11" : "h-8")}>
      <span className={cn(LABEL_COLUMN, "gap-1.5 px-5 text-muted-foreground")}>
        {/* A lane row keeps the tree's chevron slot, so its icon sits in the Session row's column;
            where the figures beside it hide, the name's tooltip holds them. */}
        <TreeRow depth={0} icon={icon} className="flex-1">
          {meta === "" ? name : <TruncatedText tip={`${name}: ${meta}`}>{name}</TruncatedText>}
        </TreeRow>
        {/* A phone's label column, and the flame graph's narrower one, have room for the name
            alone; the figures show on hover. */}
        <span className="ml-auto truncate pl-2 text-2xs text-muted-foreground tabular-nums group-data-[view=flame]/trace:hidden max-sm:hidden">
          {meta}
        </span>
      </span>
      <div className={LANE_COLUMN}>{children}</div>
    </div>
  );
}
