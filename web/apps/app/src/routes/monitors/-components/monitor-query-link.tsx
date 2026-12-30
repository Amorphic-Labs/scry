import { useCompileMetric } from "@scry/api/endpoints/monitors/monitors";
import type { MonitorOutput } from "@scry/api/model";
import { Link, useNavigate } from "@tanstack/react-router";
import SquareTerminalIcon from "lucide-react/icons/square-terminal";
import { Button, buttonVariants } from "#/components/ui/button";
import { problemText } from "#/lib/problem";
import { rangeSearchValue } from "#/lib/time-range";
import type { TimeSpan } from "#/lib/time-range";

interface MonitorQueryLinkProps {
  query: MonitorOutput["query"];
  groupBy: readonly string[];
  range: TimeSpan;
}

/** The saved query and selected window, compiled first for a metric, opened in Query. */
export function MonitorQueryLink({ query, groupBy, range }: MonitorQueryLinkProps) {
  const compile = useCompileMetric();
  const navigate = useNavigate({ from: "/monitors/$monitorId/" });
  const selectedRange = rangeSearchValue({ kind: "absolute", ...range });
  if (query.source === "sql") {
    return (
      <Link
        from="/monitors/$monitorId/"
        to="/query"
        search={{ sql: query.sql, parameters: query.parameters, range: selectedRange }}
        className={buttonVariants({ variant: "ghost" })}
      >
        <SquareTerminalIcon aria-hidden="true" data-icon="inline-start" />
        Open in Query
      </Link>
    );
  }

  return (
    <div className="flex max-w-64 flex-col items-end gap-1">
      <Button
        variant="ghost"
        loading={compile.isPending}
        onClick={() => {
          compile.mutate(
            { data: { query, group_by: [...groupBy] } },
            {
              onSuccess: ({ data }) => {
                // A failed navigation renders in the route's error component, and Query's route
                // shows an invalid link or a failed read.
                void navigate({
                  to: "/query",
                  search: { sql: data.sql, parameters: data.parameters, range: selectedRange },
                });
              },
            },
          );
        }}
      >
        <SquareTerminalIcon aria-hidden="true" data-icon="inline-start" />
        {compile.status === "error" ? "Retry Query" : "Open in Query"}
      </Button>
      {compile.status === "error" && (
        <p role="alert" className="text-xs text-critical">
          {problemText(compile.error.info) ?? "Couldn’t compile the monitor’s query. Try again."}
        </p>
      )}
    </div>
  );
}
