import {
  getResetMonitorMutationKey,
  getPatchMonitorMutationKey,
  useListActivity,
  useListAlerts,
  useListMonitors,
  usePatchMonitor,
  useResetMonitor,
} from "@scry/api/endpoints/monitors/monitors";
import type {
  AlertOutput,
  MetricInfoOutput,
  MetricUnitOutput,
  MonitorOutput,
  MonitorCategoryOutput,
} from "@scry/api/model";
import { useListMetrics } from "@scry/api/endpoints/metrics/metrics";
import { METRIC_REGISTRY } from "#/lib/time-zone";
import { useIsBelow } from "#/lib/breakpoints";
import { InlineSkeleton } from "#/components/ui/skeleton";
import { cn } from "cn";
import { useState } from "react";
import { NO_VALUE } from "#/components/charts/format";
import { metricById, metricValue } from "./monitor-draft";
import { valueText } from "./monitor-value";
import { relativeAge } from "#/lib/relative-age";
import { SEVERITIES } from "./monitor-condition";
import { useMutationState, useQueryClient } from "@tanstack/react-query";
import type { UseQueryResult } from "@tanstack/react-query";
import { getRouteApi, Link } from "@tanstack/react-router";
import { MonitorCategory, MonitorPatch } from "@scry/api/model";
import MoreHorizontalIcon from "lucide-react/icons/more-horizontal";
import PlusIcon from "lucide-react/icons/plus";
import { z } from "zod";
import { STATE_IDS, ORIGIN_IDS, monitorsSearchSchema } from "./monitors-search";
import { TableFilters } from "#/components/shell/table-filters";
import type { FacetGroup, FacetTone } from "#/components/ui/facet-rail";
import { Badge } from "#/components/ui/badge";
import { Button } from "#/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { ContextNumber } from "#/components/ui/context-number";
import { HeaderActions } from "#/components/shell/header-slots";
import { FiringAlertsPanel } from "#/components/firing-alerts-panel";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { Status } from "#/components/ui/status";
import { Switch } from "#/components/ui/switch";
import { WarningTip } from "#/components/ui/info-tip";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { TruncatedText } from "#/components/ui/truncated-text";
import { sortedRows, useColumnSort } from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import {
  magnitudeColor,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { invalidateMonitorReads } from "#/lib/monitor-reads";
import { useChangeStatus } from "./change-status";
import {
  MONITOR_GROUPS,
  monitorCounts,
  monitorFilterLabel,
  monitorState,
  monitorStatus,
  querySummary,
  SEVERITY_LABELS,
} from "#/lib/monitor-rows";
import type { MonitorRow, MonitorState } from "#/lib/monitor-rows";
import { MutesPanel } from "./mutes-panel";
import { isLowerWorse } from "./overview-data";
import { SNOOZE_DURATIONS, snoozeEnd } from "#/lib/snooze";
import { TableSkeleton } from "./table-skeleton";
import { queryPanelState } from "#/lib/query-panel-state";
import { MonitorWeek, MonitorWeekAxis, weekSpan } from "#/components/trace/monitor-week";
import { TimeTrack } from "#/components/trace/time-track";
import { MonitorStateLabel } from "#/components/ui/monitor-state-label";

const route = getRouteApi("/monitors/");

/** What every monitor change's variables hold: the monitor it saves. */
const monitorChangeSchema = z.object({ monitorId: z.string() });
const pendingSwitchSchema = monitorChangeSchema.extend({
  data: MonitorPatch,
});

/** The State facet's values, one per table group, each with its label and rail tone. */
const STATE_FACET = {
  firing: { label: "Firing", tone: "critical" },
  pending: { label: "Pending", tone: "neutral" },
  ok: { label: "OK", tone: "ok" },
  off: { label: "Off", tone: "quiet" },
} as const satisfies Record<(typeof STATE_IDS)[number], { label: string; tone: FacetTone }>;
const ORIGIN_LABELS = { builtin: "Built in", custom: "Yours" } as const;

type FacetId = "state" | "category" | "origin";
const FACET_IDS = ["state", "category", "origin"] as const satisfies readonly FacetId[];

/** The State value of a monitor in `state`, as `MONITOR_GROUPS` groups it. */
function stateValue(state: MonitorState): (typeof STATE_IDS)[number] {
  switch (state.kind) {
    case "firing":
    case "failed":
      return "firing";
    case "pending":
      return "pending";
    case "ok":
    case "waiting":
      return "ok";
    case "snoozed":
    case "off":
      return "off";
    default: {
      const unknown: never = state;
      throw new Error(`unhandled monitor state ${JSON.stringify(unknown)}`);
    }
  }
}

/** The value `row` carries in each facet. */
function facetValue(row: MonitorRow, facet: FacetId): string {
  if (facet === "state") return stateValue(row.state);
  if (facet === "category") return row.monitor.category;
  return row.monitor.origin.kind;
}

/** Whether `row` carries a picked value in every facet but `except`, which a count leaves open. */
function isPicked(
  row: MonitorRow,
  picks: Readonly<Record<FacetId, readonly string[]>>,
  except?: FacetId,
): boolean {
  return FACET_IDS.every(
    (facet) =>
      facet === except ||
      picks[facet].length === 0 ||
      picks[facet].includes(facetValue(row, facet)),
  );
}

/**
 * Monitors: every monitor, in one table grouped by where it stands (Firing, Pending, OK, Off), each
 * with its latest runs and its firings over 7 days, switched on or off or snoozed in place; then
 * the mutes. The sidebar filters it by state, category and origin.
 */
export function MonitorsPage() {
  const search = route.useSearch();
  const navigate = route.useNavigate();
  const picks: Record<FacetId, readonly string[]> = {
    state: search.state ?? [],
    category: search.category ?? [],
    origin: search.origin ?? [],
  };
  const setPicks = (facet: FacetId, values: readonly string[]) => {
    // A failed navigation renders in the route's error component.
    void navigate({
      // Only this facet's key goes through the schema, which drops a value no facet lists; the
      // rest of the search, such as the range, stays as it is.
      search: (previous) => ({
        ...previous,
        ...monitorsSearchSchema.parse({ [facet]: values.length === 0 ? undefined : values }),
      }),
    });
  };
  const monitors = useListMonitors();
  // Monitors run every minute by default, so a 30 s poll shows a change within about one run.
  const alerts = useListAlerts({ query: { refetchInterval: 30_000 } });
  const activity = useListActivity({ query: { refetchInterval: 30_000 } });
  const changes = useMonitorChanges();
  const hasThresholdColumn = !useIsBelow("lg");
  const metrics = useListMetrics({
    query: { ...METRIC_REGISTRY.query, enabled: hasThresholdColumn },
  });
  // Until the first activity read lands, the week strips draw against the moment the page opened.
  const [openedAtMs] = useState(Date.now);

  const activityById = new Map(
    (activity.data?.data.monitors ?? []).map((history) => [history.monitor_id, history]),
  );
  const rows: MonitorRow[] = (monitors.data?.data.monitors ?? []).map((monitor) => {
    const history = activityById.get(monitor.id) ?? null;
    return {
      monitor,
      activity: history,
      state: monitorState(monitor, alerts.data?.data.alerts ?? [], history),
    };
  });
  const shown = rows.filter((row) => isPicked(row, picks));
  const counts = monitorCounts(rows);
  const facetValues = (
    facet: FacetId,
    values: ReadonlyArray<{ id: string; label: string; tone?: FacetTone }>,
  ): FacetGroup["values"] =>
    values.map((value) => ({
      ...value,
      count: rows.filter(
        (row) => isPicked(row, picks, facet) && facetValue(row, facet) === value.id,
      ).length,
      isSelected: picks[facet].includes(value.id),
    }));
  const facetGroups: FacetGroup[] = [
    {
      id: "state",
      label: "State",
      values: facetValues(
        "state",
        STATE_IDS.map((id) => ({ id, ...STATE_FACET[id] })),
      ),
    },
    {
      id: "category",
      label: "Category",
      values: facetValues(
        "category",
        MonitorCategory.options.map((id: MonitorCategoryOutput) => ({
          id,
          label: monitorFilterLabel(id),
        })),
      ),
    },
    {
      id: "origin",
      label: "Origin",
      values: facetValues(
        "origin",
        ORIGIN_IDS.map((id) => ({ id, label: ORIGIN_LABELS[id] })),
      ),
    },
  ];
  const facetOf = (groupId: string): FacetId | undefined =>
    FACET_IDS.find((facet) => facet === groupId);
  const state = monitorTableState(monitors, alerts, activity, shown.length === 0);
  const warnings: string[] = [];
  if (activity.isError) {
    warnings.push(
      "Recent runs and firings didn't load, so a monitor whose last run failed reads OK, and Last fired and Fired show dashes.",
    );
  }
  const isMissingUnits = hasThresholdColumn && metrics.isError && metrics.data === undefined;
  if (isMissingUnits) warnings.push("Metric units didn't load. Affected thresholds show a dash.");
  const context = (
    <>
      <ContextNumber>{counts.firing}</ContextNumber> firing,{" "}
      {counts.failed > 0 && (
        <>
          <ContextNumber>{counts.failed}</ContextNumber> failing,{" "}
        </>
      )}
      {counts.waiting > 0 && (
        <>
          <ContextNumber>{counts.waiting}</ContextNumber> waiting for their metrics,{" "}
        </>
      )}
      <ContextNumber>{counts.on}</ContextNumber> of <ContextNumber>{counts.all}</ContextNumber>{" "}
      monitors on
    </>
  );

  return (
    <main className="flex min-w-0 flex-col section-gap page-grid">
      <h1 className="sr-only">Monitors</h1>
      <HeaderActions>
        {/* A phone keeps the button's icon alone, its label for screen readers. */}
        <Button
          variant="primary"
          size="icon-phone"
          nativeButton={false}
          render={<Link to="/monitors/new" search={{ kind: "threshold" }} />}
        >
          <PlusIcon aria-hidden="true" data-icon="inline-start" />
          <span className="max-sm:sr-only">New monitor</span>
        </Button>
      </HeaderActions>
      {/* Every firing alert no one has acknowledged or muted, one row per group, above the monitors
          they come from. */}
      <FiringAlertsPanel title="Firing" rowLimit={null} />
      <Panel
        title="Monitors by state"
        reserveReset
        actions={
          <TableFilters
            label="Filter monitors"
            // A failed navigation renders in the route’s error component.
            onClearAll={() =>
              void navigate({
                search: (previous) => ({
                  ...previous,
                  state: undefined,
                  category: undefined,
                  origin: undefined,
                }),
              })
            }
            groups={facetGroups}
            countsStatus={monitors.status}
            onToggle={(groupId, valueId) => {
              const facet = facetOf(groupId);
              if (facet === undefined) return;
              const picked = picks[facet];
              setPicks(
                facet,
                picked.includes(valueId)
                  ? picked.filter((value) => value !== valueId)
                  : [...picked, valueId],
              );
            }}
            onClear={(groupId) => {
              const facet = facetOf(groupId);
              if (facet !== undefined) setPicks(facet, []);
            }}
          />
        }
        body="flush"
        state={state}
        skeleton={
          <TableSkeleton
            rows={(monitors.data?.data.monitors.length ?? 26) + MONITOR_GROUPS.length - 1}
          />
        }
        context={
          <span className="flex flex-wrap items-center gap-x-3 gap-y-1 sm:justify-end">
            {changes.failure !== null && (
              <span role="alert" className="min-w-0 text-xs wrap-anywhere">
                <Status level="critical" label={`Couldn't save: ${changes.failure}`} />
              </span>
            )}
            {monitors.data !== undefined && activity.status !== "pending" && (
              <span className="text-xs">{context}</span>
            )}
          </span>
        }
        info={
          warnings.length === 0 ? undefined : (
            <WarningTip
              message={warnings}
              action={
                <Button
                  size="sm"
                  className="mt-1.5"
                  onClick={() => {
                    // Each read updates its own warning.
                    if (activity.isError) void activity.refetch();
                    if (isMissingUnits) void metrics.refetch();
                  }}
                >
                  Retry
                </Button>
              }
            />
          )
        }
      >
        <MonitorTable
          rows={shown}
          changes={changes}
          alerts={alerts.data?.data.alerts ?? []}
          units={
            metrics.isPending
              ? null
              : metricUnits(monitors.data?.data.monitors ?? [], metrics.data?.data.metrics ?? [])
          }
          nowMs={activity.dataUpdatedAt || openedAtMs}
        />
      </Panel>
      <MutesPanel monitors={monitors.data?.data.monitors ?? []} />
    </main>
  );
}

type PanelQuery = UseQueryResult<unknown, { readonly info?: unknown }>;

/**
 * The monitors table's state from its three reads, empty when `isEmpty`. A monitor's state needs
 * its alerts and its latest run, so the table waits for all three; a failed runs read leaves the
 * rows to show what the other two say.
 */
function monitorTableState(
  monitors: PanelQuery,
  alerts: PanelQuery,
  activity: PanelQuery,
  isEmpty: boolean,
): PanelState {
  if (alerts.status !== "success") {
    return queryPanelState(alerts, null);
  }
  if (activity.status === "pending") return { status: "pending" };
  return queryPanelState(monitors, isEmpty ? "No monitor matches these filters." : null);
}

/** The changes a row can make to its monitor, and where they stand. */
interface MonitorChanges {
  /** Saves `monitor`'s on/off switch or snooze, whichever `change` names. */
  patch: (monitor: MonitorOutput, change: MonitorPatch) => void;
  /** Drops a person's edits to built-in `monitor`. */
  reset: (monitor: MonitorOutput) => void;
  /** The ids of the monitors a change is saving now. */
  savingIds: ReadonlySet<string>;
  pendingSwitches: ReadonlyMap<string, boolean>;
  /** What the newest failure said among the monitors whose latest change failed; null when none. */
  failure: string | null;
}

/** The page's monitor changes, each refetching the table's reads once it saves. */
function useMonitorChanges(): MonitorChanges {
  const queryClient = useQueryClient();
  // Each change returns the refetch, so its control stays busy until the table shows it.
  const refetch = () => invalidateMonitorReads(queryClient);
  const patch = usePatchMonitor({ mutation: { onSuccess: refetch } });
  const reset = useResetMonitor({ mutation: { onSuccess: refetch } });
  // Preview only the requested switch position. The server still owns the row's state and group.
  const pending = useMutationState({
    filters: { mutationKey: getPatchMonitorMutationKey(), status: "pending" },
    select: ({ state }) => pendingSwitchSchema.parse(state.variables),
  });
  const { savingSubjects, failure } = useChangeStatus(
    [getPatchMonitorMutationKey(), getResetMonitorMutationKey()],
    (variables) => monitorChangeSchema.parse(variables).monitorId,
  );
  return {
    patch: (monitor, change) => {
      patch.mutate({ monitorId: monitor.id, data: change });
    },
    reset: (monitor) => {
      reset.mutate({ monitorId: monitor.id });
    },
    savingIds: savingSubjects,
    pendingSwitches: new Map(
      pending.flatMap(({ monitorId, data }) =>
        data.is_enabled === undefined ? [] : [[monitorId, data.is_enabled] as const],
      ),
    ),
    failure,
  };
}

interface MonitorTableProps {
  rows: readonly MonitorRow[];
  changes: MonitorChanges;
  /** The open alerts, which date a firing monitor's last fire. */
  alerts: readonly AlertOutput[];
  /** Each metric monitor's threshold unit by id. Null while the registry loads. */
  units: ReadonlyMap<string, MetricUnitOutput> | null;
  /** When the activity read answered, which its 7 days end at. */
  nowMs: number;
}

type SortKey = "name" | "fired";

/** The table's sortable columns; its groups keep their order by state. */
const SORT_COLUMNS = {
  name: { key: "name", label: "Name", isNumeric: false, className: "" },
  fired: { key: "fired", label: "Fired, 7 d", isNumeric: true, className: "" },
} as const satisfies Record<SortKey, Column<SortKey>>;
const DEFAULT_SORT = { key: "name", direction: "ascending" } as const;

/** How many times `row`'s monitor fired over the 7 days. */
function firedCount(row: MonitorRow): number {
  return (row.activity?.daily_firing_counts ?? []).reduce((sum, count) => sum + count, 0);
}

/**
 * Monitors grouped by state (Firing, Pending, OK, Off) under one header: each row's switch, name,
 * what it watches and its threshold, its state, when it last fired and how often over 7 days, and
 * its week on the header's shared ruler. A row that needs a look takes its status's tint; an Off
 * row is muted.
 */
function MonitorTable({ rows, changes, alerts, units, nowMs }: MonitorTableProps) {
  const search = route.useSearch();
  const navigate = route.useNavigate();
  const peak = Math.max(1, ...rows.flatMap((row) => row.activity?.daily_firing_counts ?? []));
  const firedMax = Math.max(0, ...rows.map(firedCount));
  const { sort, headerSort, isChanged, reset } = useColumnSort<SortKey>({
    initial: DEFAULT_SORT,
    columns: Object.values(SORT_COLUMNS),
    control: {
      sort: {
        key: search.sort ?? DEFAULT_SORT.key,
        direction: search.direction ?? DEFAULT_SORT.direction,
      },
      onChange: (next) => {
        const isDefault =
          next.key === DEFAULT_SORT.key && next.direction === DEFAULT_SORT.direction;
        // A sort is a view of this page, not a step to go Back through; the default stays out of
        // the URL. A failed navigation renders in the route's error component.
        void navigate({
          search: (previous) => ({
            ...previous,
            sort: isDefault ? undefined : next.key,
            direction: isDefault ? undefined : next.direction,
          }),
          replace: true,
        });
      },
    },
  });
  const sorted = sortedRows(
    rows.map((row) => ({ ...row, id: row.monitor.id })),
    (row) => (sort.key === "fired" ? firedCount(row) : row.monitor.name.toLowerCase()),
    sort.direction,
  );
  return (
    <Table scroll="page" view={{ isChanged, onReset: reset }}>
      <TableHeader>
        <TableRow>
          <TableHead>
            <span className="sr-only">On</span>
          </TableHead>
          <TableHead sort={headerSort(SORT_COLUMNS.name)} isFill>
            Name
          </TableHead>
          <TableHead className={QUERY_COLUMN}>Watches</TableHead>
          <TableHead className={THRESHOLD_COLUMN}>Threshold</TableHead>
          <TableHead>State</TableHead>
          <TableHead className={LAST_FIRED_COLUMN}>Last fired</TableHead>
          <TableHead
            variant="numeric"
            className={FIRED_COLUMN}
            sort={headerSort(SORT_COLUMNS.fired)}
          >
            Fired, 7 d
          </TableHead>
          <TableHead className={WEEK_COLUMN}>
            <span className="sr-only">Last 7 days: firings per day and recent runs</span>
            <span aria-hidden="true" className="block">
              <MonitorWeekAxis nowMs={nowMs} />
            </span>
          </TableHead>
          <TableHead className={ACTIONS_COLUMN}>
            <span className="sr-only">Actions</span>
          </TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {/* One flat keyed list, so a row whose state changes moves to its new group as the same
            element and keeps the focus of the control that changed it. */}
        {MONITOR_GROUPS.flatMap(({ title, states }) => {
          const groupRows = sorted.filter((row) => states.some((kind) => kind === row.state.kind));
          if (groupRows.length === 0) return [];
          return [
            <TableRow key={`group:${title}`}>
              {/* A full 32px row, so its rules sit one row from the next (web/DESIGN.md "Sections"). */}
              <TableCell colSpan={2}>
                <span className="text-xs font-medium text-muted-foreground">{title}</span>
                <span className="ml-2 text-xs text-fg-3 tabular-nums">{groupRows.length}</span>
              </TableCell>
              {/* One cell per later column, hidden as its header is: a cell spanning them all
                  would keep the columns a phone hides. */}
              {GROUP_FILLERS.map(({ column, className }) => (
                <TableCell key={column} aria-hidden="true" className={className}>
                  {/* The week's track runs through the group's row, so the cursor line through
                      the column never breaks. */}
                  {className === WEEK_COLUMN && (
                    <TimeTrack span={weekSpan(nowMs)} className="h-8" />
                  )}
                </TableCell>
              ))}
            </TableRow>,
            ...groupRows.map((row) => (
              <MonitorTableRow
                key={row.monitor.id}
                row={row}
                changes={changes}
                lastFired={lastFired(row, alerts, nowMs)}
                units={units}
                nowMs={nowMs}
                peak={peak}
                firedMax={firedMax}
              />
            )),
          ];
        })}
      </TableBody>
    </Table>
  );
}

// The columns a narrower page hides, so Name keeps room for a name: Watches below 1600px (the
// monitor's page and the row's tooltip carry it), Threshold and Last fired below lg, the week below
// md, and the rest on a phone, where the row's actions wait on the monitor's own page. Every column
// is as wide as its content, the week's timeline a fixed width, and Name fills the rest (web/
// DESIGN.md "Interactions").
const QUERY_COLUMN = "hidden min-[1600px]:table-cell";
const THRESHOLD_COLUMN = "hidden lg:table-cell";
const LAST_FIRED_COLUMN = "hidden lg:table-cell";
const FIRED_COLUMN = "hidden sm:table-cell";
const WEEK_COLUMN = "hidden w-72 md:table-cell";
const ACTIONS_COLUMN = "hidden sm:table-cell";
// Keyed by column, since two columns hide at the same width and share a class.
const GROUP_FILLERS = [
  { column: "query", className: QUERY_COLUMN },
  { column: "threshold", className: THRESHOLD_COLUMN },
  { column: "state", className: "" },
  { column: "last-fired", className: LAST_FIRED_COLUMN },
  { column: "fired", className: FIRED_COLUMN },
  { column: "week", className: WEEK_COLUMN },
  { column: "actions", className: ACTIONS_COLUMN },
] as const;

/**
 * When `row`'s monitor last fired: an open alert's start, else the newest of its 7 days with a
 * firing; null when it didn't fire in them.
 */
function lastFired(row: MonitorRow, alerts: readonly AlertOutput[], nowMs: number): string | null {
  const openSince = alerts.flatMap(({ monitor_id: monitorId, state }) =>
    monitorId === row.monitor.id && state.kind === "firing" ? [Date.parse(state.fired_at)] : [],
  );
  if (openSince.length > 0) return relativeAge(nowMs - Math.max(...openSince));
  const counts = row.activity?.daily_firing_counts ?? [];
  // Each day is the 24 hours ending that many days before now, the last ending now.
  const daysAgo = counts.toReversed().findIndex((count) => count > 0);
  if (daysAgo === -1) return null;
  return daysAgo === 0 ? "in the last day" : `${String(daysAgo)}–${String(daysAgo + 1)} d ago`;
}

/** A threshold monitor's crossing level, critical first, as "≥ 25%"; any row for a match monitor. */
function thresholdText(monitor: MonitorOutput, unit: MetricUnitOutput | null): string {
  const { condition } = monitor;
  if (condition.kind === "match") return "Any row";
  const sign = condition.comparison === "at_least" ? "≥" : "≤";
  const level = condition.thresholds.critical ?? condition.thresholds.warning;
  return level === null ? NO_VALUE : `${sign} ${valueText(level.value, unit)}`;
}

/** A threshold monitor's crossing level, with every level and its resolve point in a card on hover. */
function ThresholdCell({
  monitor,
  units,
}: {
  monitor: MonitorOutput;
  units: MonitorTableProps["units"];
}) {
  const { condition } = monitor;
  const unit = units?.get(monitor.id) ?? null;
  if (condition.kind === "threshold" && monitor.query.source === "metric" && unit === null) {
    // Showing a raw value here can turn a dollar threshold into billions of nano-dollars.
    return units === null ? (
      <InlineSkeleton aria-hidden="true" className="h-3 w-12" />
    ) : (
      <Dash label="Threshold unit unavailable" />
    );
  }
  const sign = isLowerWorse(condition) ? "≤" : "≥";
  return (
    <Tooltip>
      <TooltipTrigger render={<span className="block truncate text-xs" />}>
        {thresholdText(monitor, unit)}
      </TooltipTrigger>
      <TooltipContent>
        <CardTitle>{condition.kind === "match" ? "Fires on each row" : "Fires at"}</CardTitle>
        {condition.kind === "match" ? (
          <CardRow name="Severity">{SEVERITY_LABELS[condition.severity]}</CardRow>
        ) : (
          SEVERITIES.flatMap((severity) => {
            const level = condition.thresholds[severity];
            if (level === null) return [];
            return [
              <CardRow
                key={severity}
                name={SEVERITY_LABELS[severity]}
                detail={
                  level.resolve_at === null
                    ? undefined
                    : `Resolves at ${valueText(level.resolve_at, unit)}`
                }
              >
                {sign} {valueText(level.value, unit)}
              </CardRow>,
            ];
          })
        )}
      </TooltipContent>
    </Tooltip>
  );
}

function MonitorTableRow({
  row,
  changes,
  lastFired: lastFiredText,
  units,
  nowMs,
  peak,
  firedMax,
}: {
  row: MonitorRow;
  changes: MonitorChanges;
  lastFired: string | null;
  units: MonitorTableProps["units"];
  nowMs: number;
  peak: number;
  firedMax: number;
}) {
  const { monitor, state, activity } = row;
  const isSaving = changes.savingIds.has(monitor.id);
  const isOff = state.kind === "off" || state.kind === "snoozed";
  const fired = firedCount(row);
  // A firing, failed or pending monitor needs a look: its row takes its status's tint.
  const { level } = monitorStatus(state);
  return (
    <TableRow
      {...(level === "critical" || level === "warning" ? { level } : {})}
      // An Off or snoozed monitor runs nothing, so its row steps back.
      tone={isOff ? "muted" : "fg-1"}
    >
      <TableCell>
        {/* The name link covers the whole row. Keep the switch and its hit area above it. */}
        <Switch
          className="z-1 align-middle"
          checked={changes.pendingSwitches.get(monitor.id) ?? monitor.is_enabled}
          aria-busy={isSaving || undefined}
          disabled={isSaving}
          aria-label={`${monitor.name} runs`}
          onCheckedChange={(checked) => {
            changes.patch(monitor, { is_enabled: checked });
          }}
        />
      </TableCell>
      <TableCell>
        <div className="flex min-w-0 items-center gap-2 max-sm:py-1.5">
          {/* A phone wraps the name over two lines rather than cut it short. */}
          <TruncatedText
            render={<Link to="/monitors/$monitorId" params={{ monitorId: monitor.id }} />}
            variant="row-link"
            className={cn(
              "max-w-72 shrink hover:underline max-sm:leading-4.5 max-sm:whitespace-normal",
              !isOff && "text-foreground",
            )}
          >
            {monitor.name}
          </TruncatedText>
          {/* Most monitors are built in, so only a person's own carries a tag; the Origin facet
              and the monitor's page name either. */}
          {monitor.origin.kind === "custom" && <Badge className="shrink-0">Yours</Badge>}
          {monitor.origin.kind === "builtin" && monitor.origin.is_edited && (
            <Badge className="shrink-0">Edited</Badge>
          )}
        </div>
      </TableCell>
      <TableCell className={QUERY_COLUMN}>
        <TruncatedText className="max-w-96">{querySummary(monitor)}</TruncatedText>
      </TableCell>
      <TableCell className={THRESHOLD_COLUMN}>
        <ThresholdCell monitor={monitor} units={units} />
      </TableCell>
      <TableCell>
        <MonitorStateLabel state={state} />
      </TableCell>
      <TableCell className={LAST_FIRED_COLUMN}>
        <span className="block truncate text-xs">
          {lastFiredText ?? <Dash label="Didn't fire in 7 days" />}
        </span>
      </TableCell>
      <TableCell
        variant="numeric"
        className={FIRED_COLUMN}
        // Firings compare in size, in the failure tone (web/DESIGN.md "Colour").
        tint={magnitudeColor(fired, firedMax, "critical")}
      >
        {activity === null ? <Dash label="Firings unknown" /> : fired.toLocaleString()}
      </TableCell>
      <TableCell variant="chart" className={WEEK_COLUMN}>
        {isOff ? (
          <Dash label="Not running, so no runs or firings" />
        ) : (
          // The Fired column holds the week's count, so the strip shows none of its own; each
          // day and run mark reads its own tip.
          <MonitorWeek
            counts={activity?.daily_firing_counts ?? []}
            runs={activity?.recent_runs ?? []}
            nowMs={nowMs}
            peak={peak}
            hasCount={false}
          />
        )}
      </TableCell>
      <TableCell className={`${ACTIONS_COLUMN} text-right`}>
        <DropdownMenu>
          {/* The row's controls wait for its change to show, so a second one never races it. */}
          <DropdownMenuTrigger
            disabled={isSaving}
            render={
              <Button
                variant="ghost"
                size="icon-sm"
                // The glyph, not the hover box, ends on the 20px edge.
                className="-mr-1.25"
                aria-label={`Actions for ${monitor.name}`}
              >
                <MoreHorizontalIcon aria-hidden="true" className="size-3.5" />
              </Button>
            }
          />
          <DropdownMenuContent align="end">
            <DropdownMenuGroup>
              {state.kind === "snoozed" ? (
                <DropdownMenuItem
                  onClick={() => {
                    changes.patch(monitor, { disabled_until: null });
                  }}
                >
                  Wake now
                </DropdownMenuItem>
              ) : (
                SNOOZE_DURATIONS.map(({ label, durationMs }) => (
                  <DropdownMenuItem
                    key={label}
                    onClick={() => {
                      changes.patch(monitor, { disabled_until: snoozeEnd(durationMs) });
                    }}
                  >
                    Snooze for {label}
                  </DropdownMenuItem>
                ))
              )}
              {monitor.origin.kind === "builtin" && monitor.origin.is_edited && (
                <DropdownMenuItem
                  onClick={() => {
                    changes.reset(monitor);
                  }}
                >
                  Reset to default
                </DropdownMenuItem>
              )}
            </DropdownMenuGroup>
          </DropdownMenuContent>
        </DropdownMenu>
      </TableCell>
    </TableRow>
  );
}

/** A muted dash where an off monitor has nothing to draw, `label` for screen readers. */
function Dash({ label }: { label: string }) {
  return (
    <span className="text-muted-foreground">
      <span aria-hidden="true">–</span>
      <span className="sr-only">{label}</span>
    </span>
  );
}

/** Each metric monitor's value unit, by monitor id, from the registry's `metrics`. */
function metricUnits(
  monitors: readonly MonitorOutput[],
  metrics: readonly MetricInfoOutput[],
): Map<string, MetricUnitOutput> {
  return new Map(
    monitors.flatMap(({ id, query }) => {
      if (query.source !== "metric") return [];
      const unit = metricValue(metricById(metrics, query.metric_id), query.value_name)?.unit;
      return unit === undefined ? [] : [[id, unit] as const];
    }),
  );
}
