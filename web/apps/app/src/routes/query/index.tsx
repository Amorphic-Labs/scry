import { getDescribeSchemaQueryOptions } from "@scry/api/endpoints/monitors/monitors";
import { noop } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";
import { QueryPage } from "./-components/query-page";
import { querySearch } from "./-components/query-input";

export const Route = createFileRoute("/query/")({
  validateSearch: querySearch,
  staticData: { time: "range" },
  loaderDeps: ({ search: { sql, parameters } }) => ({ sql, parameters }),
  loader: ({ context: { queryClient } }) => {
    // The editor and Library show a failed schema read; hovering never runs custom SQL.
    void queryClient.query({ ...getDescribeSchemaQueryOptions(), staleTime: "static" }).catch(noop);
    return { nowMs: Date.now() };
  },
  head: () => ({ meta: [{ title: "Query · scry" }] }),
  component: QueryRoute,
});

function QueryRoute() {
  const { sql, parameters } = Route.useSearch();
  const { nowMs } = Route.useLoaderData();
  const query = sql === undefined ? null : { sql, parameters };
  return <QueryPage initialQuery={query} nowMs={nowMs} />;
}
