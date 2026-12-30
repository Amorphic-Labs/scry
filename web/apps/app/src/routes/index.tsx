import { HistoryImportNotice } from "#/components/history-import-notice";
import { HeaderActions } from "#/components/shell/header-slots";
import { z } from "zod";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { Button } from "#/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { Composition } from "./-home/composition";
import { HOME_GROUPS, HOME_GROUP_KEYS, HOME_METRIC_KEYS } from "./-home/home-trend";
import { createFileRoute } from "@tanstack/react-router";
import { DEFAULT_SPEND_BASIS } from "#/lib/billing";
import { prefetchHistoryImport } from "#/lib/history-import";
import { rangeSpan, searchCompare, searchRange, useTimeWindow } from "#/lib/time-range";
import { prefetchZoned, useMetricTimeZone } from "#/lib/time-zone";
import { CostliestBlock } from "./-home/costliest-block";
import { FailuresBlock } from "./-home/failures-block";
import { LatencyBlock } from "./-home/latency-block";
import { RecentBlock } from "./-home/recent-block";
import { RunningBlock } from "./-home/running-block";
import { HeadlineStrip } from "./-home/headline-strip";
import { prefetchHomeZoned, prefetchHomeZoneFree } from "./-home/home-queries";
import { MoneyBlock } from "./-home/money-block";
import { QuotaBlock } from "./-home/quota-block";
import { Panel } from "#/components/ui/panel";
import { SessionSwimlanes } from "./-home/session-swimlanes";
import { SpendTrack } from "./-home/spend-track";

const HomeMetric = z.enum(HOME_METRIC_KEYS);
const HomeGrouping = z.enum(HOME_GROUP_KEYS);
const homeSearchSchema = z.object({
  view: HomeMetric.optional().catch(undefined),
  group: HomeGrouping.optional().catch(undefined),
});

export const Route = createFileRoute("/")({
  validateSearch: homeSearchSchema,
  staticData: { hasMoney: true, hasPhoneBasisInPage: true },
  loaderDeps: ({ search }) => ({
    range: search.range,
    compare: search.compare,
    zone: search.zone,
    basis: search.basis,
  }),
  loader: ({ context: { queryClient }, deps, preload }) => {
    const timeWindow = { range: searchRange(deps), compare: searchCompare(deps) };
    // The instant the chart bucket is picked at, which the page reads back, so its keys are the
    // prefetched ones and stay fixed until the next navigation.
    const nowMs = Date.now();
    prefetchHistoryImport(queryClient);
    prefetchHomeZoneFree(queryClient, timeWindow, nowMs, {
      basis: deps.basis ?? DEFAULT_SPEND_BASIS,
      isPreload: preload,
    });
    // The figures are cut in the zone, so their reads wait for the install's zones; the page
    // doesn't.
    prefetchZoned(queryClient, deps.zone, (timeZone) => {
      prefetchHomeZoned(queryClient, timeWindow, nowMs, timeZone);
    });
    return { nowMs };
  },
  head: () => ({ meta: [{ title: "Home · scry" }] }),
  component: Home,
});

/** The toolbar changes the measure. The split belongs to the trend alone. */
function Home() {
  const timeWindow = useTimeWindow();
  const timeZone = useMetricTimeZone();
  const { nowMs } = Route.useLoaderData();
  const { view = "spend", group = "model" } = Route.useSearch();
  const navigate = Route.useNavigate();
  // Failed navigations surface in the route's error boundary.
  const select = (next: z.output<typeof homeSearchSchema>) =>
    void navigate({
      search: (previous) => ({ ...previous, ...next }),
      replace: true,
      resetScroll: false,
    });

  const at = { timeWindow, nowMs, timeZone };
  return (
    <main className="flex flex-col section-gap page-grid">
      <h1 className="sr-only">Home</h1>
      <HistoryImportNotice />
      <HeaderActions>
        <ToggleGroup
          variant="segmented"
          aria-label="Home metric"
          size="toolbar"
          value={[view]}
          onValueChange={([key]) => {
            const parsed = HomeMetric.safeParse(key);
            if (parsed.success) select({ view: parsed.data });
          }}
        >
          <ToggleGroupItem value="spend">Cost</ToggleGroupItem>
          <ToggleGroupItem value="tokens">Tokens</ToggleGroupItem>
        </ToggleGroup>
      </HeaderActions>
      <HeadlineStrip {...at} metric={view} />
      <Panel title="Usage trend" heading="hidden" state={{ status: "success" }} body="flush">
        <SpendTrack
          {...at}
          span={rangeSpan(timeWindow.range, nowMs)}
          metric={view}
          group={group}
          actions={
            <DropdownMenu>
              <DropdownMenuTrigger
                render={
                  <Button variant="menu" className="-mr-2.5 min-w-0 shrink">
                    <span className="truncate">By {HOME_GROUPS[group].toLowerCase()}</span>{" "}
                    <ChevronDownIcon aria-hidden="true" data-icon="inline-end" />
                  </Button>
                }
              />
              <DropdownMenuContent align="end">
                <DropdownMenuRadioGroup
                  value={group}
                  onValueChange={(key: string) => {
                    const parsed = HomeGrouping.safeParse(key);
                    if (parsed.success) select({ group: parsed.data });
                  }}
                >
                  {HOME_GROUP_KEYS.map((key) => (
                    <DropdownMenuRadioItem key={key} value={key} closeOnClick>
                      {HOME_GROUPS[key]}
                    </DropdownMenuRadioItem>
                  ))}
                </DropdownMenuRadioGroup>
              </DropdownMenuContent>
            </DropdownMenu>
          }
        />
      </Panel>
      <Composition {...at} metric={view} />
      <MoneyBlock {...at} />
      <SessionSwimlanes timeWindow={timeWindow} nowMs={nowMs} />
      <div className="grid section-gap lg:grid-cols-home">
        <QuotaBlock timeZone={timeZone} />
        <RunningBlock />
      </div>
      <div className="grid section-gap lg:grid-cols-home">
        <RecentBlock timeWindow={timeWindow} nowMs={nowMs} />
        <CostliestBlock {...at} />
      </div>
      <div className="grid section-gap lg:grid-cols-home">
        <FailuresBlock timeWindow={timeWindow} nowMs={nowMs} />
        <LatencyBlock {...at} />
      </div>
    </main>
  );
}
