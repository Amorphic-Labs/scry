import type { QueryResultOutput } from "@scry/api/model";
import { useState } from "react";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { QueryChart } from "./query-chart";
import { QueryGrid } from "./query-grid";
import {
  QUERY_CATEGORIES_MAX,
  QUERY_SERIES_MAX,
  QUERY_SHAPES,
  queryChartFit,
} from "./query-result";
import type { QueryChartFit, QueryShape } from "./query-result";
import type { ResultView } from "./result-view-toggle";

interface QueryResultsProps {
  answer: QueryResultOutput;
  /** The view the title row's toggle picked; a chart only where the answer suits one. */
  view: ResultView;
  /** The zone the page shows times in. */
  timeZone: string;
  /** The result columns, by index, the reader hid from the grid. */
  hiddenColumns: ReadonlySet<number>;
  /** Restores the grid's default view; none for a faded copy of an older answer. */
  onResetView?: () => void;
}

/**
 * A query's answer, as a grid first, and as a chart when its columns suit one: a time or category
 * column and a number, in few enough series to read.
 */
export function QueryResults({
  answer,
  view,
  timeZone,
  hiddenColumns,
  onResetView,
}: QueryResultsProps) {
  const fit = queryChartFit(answer);
  return view === "chart" && fit.fit !== "none" ? (
    <ChartView fit={fit} />
  ) : (
    <QueryGrid
      answer={answer}
      timeZone={timeZone}
      hiddenColumns={hiddenColumns}
      {...(onResetView === undefined ? {} : { onResetView })}
    />
  );
}

/** The chart a result suits, or why it has too many series or categories to draw. */
function ChartView({ fit }: { fit: Exclude<QueryChartFit, { fit: "none" }> }) {
  const [shape, setShape] = useState<QueryShape | null>(null);
  if (fit.fit === "too-many") {
    return (
      <p className="px-5 py-4 text-sm text-muted-foreground">
        {fit.of === "series"
          ? `Too many series to chart: ${fit.count.toLocaleString()}, past the ${String(QUERY_SERIES_MAX)} a key can show. Group by fewer columns to chart it.`
          : `Too many categories to chart: ${fit.count.toLocaleString()}, past the ${String(QUERY_CATEGORIES_MAX)} an axis can label.`}
      </p>
    );
  }
  const { plot } = fit;
  // Lines read a trend over time; bars compare categories.
  const shown = shape ?? (plot.axis.kind === "time" ? "line" : "bars");
  return (
    <div>
      {/* The chart's own title row, its shape switch at the right like a section's. */}
      <div className="section-head">
        <h2 className="section-title">{plot.valueColumns.join(", ")}</h2>
        <span className="min-w-0 truncate text-xs text-muted-foreground">
          over {plot.axis.column}
          {plot.splitColumns.length > 0 && `, by ${plot.splitColumns.join(", ")}`}
        </span>
        <ToggleGroup
          className="ml-auto"
          variant="segmented"
          aria-label="Chart shape"
          value={[shown]}
          onValueChange={(values) => {
            const next = QUERY_SHAPES.find((candidate) => candidate.shape === values[0]);
            if (next !== undefined) setShape(next.shape);
          }}
        >
          {QUERY_SHAPES.map(({ shape: kind, label }) => (
            <ToggleGroupItem key={kind} value={kind}>
              {label}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      </div>
      <div className="px-5 py-(--section-head-gap)">
        <QueryChart plot={plot} shape={shown} />
      </div>
    </div>
  );
}
