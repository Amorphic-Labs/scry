import {
  getMetricQueryKey,
  getMetricQueryOptions,
  metric,
} from "@scry/api/endpoints/metrics/metrics";
import type { MetricQueryResult } from "@scry/api/endpoints/metrics/metrics";
import type { MetricParams, MetricResponseOutput, MetricSeriesOutput } from "@scry/api/model";

/**
 * Query options for metric `metricId`'s whole answer to `params`: the generated options, whose
 * query function reads page after page until `next_page_token` is null and answers with every
 * page's series, in order. The key is the generated one with a `"pages"` segment after it, so a
 * whole answer never shares an entry with the generated one-page read. A page that takes longer
 * than the client's `REQUEST_TIMEOUT_MS` fails the read with a `TimeoutError`.
 */
export function metricPagesQueryOptions(
  metricId: string,
  params: MetricParams,
): ReturnType<typeof getMetricQueryOptions<MetricQueryResult>> {
  const queryKey = [...getMetricQueryKey(metricId, params), "pages"];
  return {
    ...getMetricQueryOptions(metricId, params, { query: { queryKey } }),
    queryFn: async ({ signal }) => {
      let page = await metric(metricId, params, { signal });
      const table = page.data.table;
      const series = [...page.data.series];
      while (page.data.next_page_token !== null) {
        const pageToken = page.data.next_page_token;
        // oxlint-disable-next-line no-await-in-loop -- each page's token comes from the page before
        page = await metric(
          metricId,
          { ...params, ...(table == null ? {} : { table }), page_token: pageToken },
          { signal },
        );
        series.push(...page.data.series);
      }
      return { ...page, data: { ...page.data, series } };
    },
  };
}

/**
 * `series`' value of the dimension `name`, or null when the API doesn't know it. A response without
 * the dimension breaks the metric's contract.
 */
export function dimensionOf(
  response: MetricResponseOutput,
  series: MetricSeriesOutput,
  name: string,
): string | null {
  const value = series.dimensions[response.dimensions.indexOf(name)];
  if (value === undefined) {
    throw new Error(`cannot read dimension ${name} of metric ${response.metric}`);
  }
  return value;
}

/** `series`' key by its values of `names`, so the series of two answers pair up. */
export function seriesKey(
  response: MetricResponseOutput,
  series: MetricSeriesOutput,
  names: readonly string[],
): string {
  return JSON.stringify(names.map((name) => dimensionOf(response, series, name)));
}

/** `series`' value `name` at each of its points. A response without the value breaks its metric. */
export function valuesOf(
  response: MetricResponseOutput,
  series: MetricSeriesOutput,
  name: string,
): Array<number | null> {
  const index = response.values.findIndex((value) => value.name === name);
  if (index === -1) throw new Error(`cannot read value ${name} of metric ${response.metric}`);
  return series.points.map((point) => point.values[index] ?? null);
}
