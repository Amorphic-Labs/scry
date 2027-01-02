import { getRunQueryUrl, useCompileMetric } from "@scry/api/endpoints/monitors/monitors";
import type { MonitorOutput, QueryRequest } from "@scry/api/model";
import { Link, useNavigate } from "@tanstack/react-router";
import SquareTerminalIcon from "lucide-react/icons/square-terminal";
import { useState } from "react";
import { Button, buttonVariants } from "#/components/ui/button";
import { CodeBlock } from "#/components/ui/code-block";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "#/components/ui/dialog";
import { sentenceCase } from "#/lib/inbox";
import { problemFieldErrors, problemText } from "#/lib/problem";
import { rangeSearchValue } from "#/lib/time-range";
import type { TimeSpan } from "#/lib/time-range";

interface MonitorQueryLinkProps {
  query: MonitorOutput["query"];
  groupBy: readonly string[];
  range: TimeSpan;
}

/** Open the selected window in Query, or show the metric request when it has no SQL. */
export function MonitorQueryLink({ query, groupBy, range }: MonitorQueryLinkProps) {
  const compile = useCompileMetric();
  const [requested, setRequested] = useState(range);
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

  if (compile.status === "error") {
    const refusal = problemFieldErrors(compile.error.info, {
      fields: new Map([["query/metric_id", "metric"]]),
      form: "form",
    }).get("metric");
    if (refusal !== undefined) {
      const request: QueryRequest = {
        query,
        group_by: [...groupBy],
        range_start: new Date(requested.startMs).toISOString(),
        range_end: new Date(requested.startMs + requested.durationMs).toISOString(),
      };
      return (
        <Dialog defaultOpen>
          <DialogTrigger
            render={<Button variant="ghost" aria-label="Show metric query" />}
            onClick={() => setRequested(range)}
          >
            <SquareTerminalIcon aria-hidden="true" data-icon="inline-start" />
            Show metric query
          </DialogTrigger>
          <DialogContent className="sm:max-w-lg">
            <DialogHeader>
              <DialogTitle>Metric query</DialogTitle>
              <DialogDescription>{sentenceCase(refusal)}</DialogDescription>
            </DialogHeader>
            <code>POST {getRunQueryUrl()}</code>
            <CodeBlock code={JSON.stringify(request, null, 2)} isWrappedAtFirst />
          </DialogContent>
        </Dialog>
      );
    }
  }
  return (
    <div className="flex max-w-64 flex-col items-end gap-1">
      <Button
        variant="ghost"
        loading={compile.isPending}
        onClick={() => {
          setRequested(range);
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
