import type { QueryResultOutput } from "@scry/api/model";
import ChartLineIcon from "lucide-react/icons/chart-line";
import TableIcon from "lucide-react/icons/table";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { queryChartFit } from "./query-result";

const VIEWS = ["table", "chart"] as const;
export type ResultView = (typeof VIEWS)[number];

interface ResultViewToggleProps {
  answer: QueryResultOutput;
  view: ResultView;
  onChange: (view: ResultView) => void;
}

/** The Table and Chart switch for the results' title row; null when `answer` suits no chart. */
export function ResultViewToggle({ answer, view, onChange }: ResultViewToggleProps) {
  if (queryChartFit(answer).fit === "none") return null;
  return (
    <ToggleGroup
      variant="segmented"
      aria-label="Result view"
      value={[view]}
      onValueChange={(values) => {
        const next = VIEWS.find((candidate) => candidate === values[0]);
        if (next !== undefined) onChange(next);
      }}
    >
      <ToggleGroupItem value="table">
        <TableIcon aria-hidden="true" />
        Table
      </ToggleGroupItem>
      <ToggleGroupItem value="chart">
        <ChartLineIcon aria-hidden="true" />
        Chart
      </ToggleGroupItem>
    </ToggleGroup>
  );
}
