import type {
  AlertOutput,
  MonitorChangeOutput,
  MonitorMatchHistoryOutput,
  MonitorMatchRetentionOutput,
  MonitorMatchRowOutput,
  MonitorMatchRunOutput,
  MonitorRunOutput,
} from "@scry/api/model";
import type { ReactNode } from "react";
import { useInfiniteQuery } from "@tanstack/react-query";
import {
  countOf,
  formatCount,
  formatDuration,
  formatValue,
  NO_VALUE,
} from "#/components/charts/format";
import { Status } from "#/components/ui/status";
import { TruncatedText } from "#/components/ui/truncated-text";
import { ShowAllRow, useRowLimit } from "#/components/ui/sortable-table";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { RefreshWarning } from "#/components/refresh-warning";
import { formatDimensionValue, hasAccountGroup, uniqueGroupHarness } from "#/lib/group-label";
import { useQuotaAccountNames } from "#/lib/quota-account-names";
import { failedPanel } from "#/lib/refresh-failure";
import { Button } from "#/components/ui/button";
import { alertForKey, changeLabel, observedKeys } from "./overview-data";
import { overviewMatchesOptions } from "./overview-queries";
import { TableSkeleton } from "./table-skeleton";
import { AlertLink } from "./alert-link";
import { AlertStatus, alertTint } from "./alert-status";
import { FiringsTable } from "./firings-table";
import { Moment } from "./moment";

/** Keys proved by returned successful runs, with bounds confined to those returned runs. */
function MatchesTable({
  runs,
  alerts,
}: {
  runs: readonly MonitorRunOutput[];
  alerts: readonly AlertOutput[];
}) {
  const keys = observedKeys(runs);
  const { visible, showAllState } = useRowLimit(keys);
  const accountNames = useQuotaAccountNames({
    isEnabled: visible.some(({ group }) => hasAccountGroup(group)),
  });
  if (keys.length === 0)
    return (
      <p className="px-5 py-3 text-sm text-muted-foreground">
        No matching key was recorded in the returned runs.
      </p>
    );
  const columns = [
    ...new Set(keys.flatMap(({ group }) => group.map(({ dimension }) => dimension))),
  ];
  return (
    <Table variant="ruled">
      <TableHeader>
        <TableRow>
          {columns.length === 0 ? (
            <TableHead>Key</TableHead>
          ) : (
            columns.map((column) => <TableHead key={column}>{column}</TableHead>)
          )}
          <TableHead>State</TableHead>
          <TableHead className="hidden sm:table-cell">First observed</TableHead>
          <TableHead className="hidden md:table-cell">Last observed</TableHead>
          <TableHead className="text-right">Item</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {visible.map((key) => {
          const alert = alertForKey(key.key, alerts);
          const rowHarness = uniqueGroupHarness(key.group);
          return (
            <TableRow key={key.key} {...alertTint(alert)}>
              {columns.length === 0 ? (
                <TableCell>All rows</TableCell>
              ) : (
                columns.map((column) => {
                  const raw =
                    key.group.find(({ dimension }) => dimension === column)?.value ?? null;
                  const formatted = formatDimensionValue(column, raw, {
                    harness: rowHarness,
                    accountNames,
                  });
                  return (
                    <TableCell key={column}>
                      <TruncatedText
                        className="max-w-80 text-xs"
                        {...(raw !== null && formatted !== raw ? { tip: raw } : {})}
                      >
                        {formatted}
                      </TruncatedText>
                    </TableCell>
                  );
                })
              )}
              <TableCell>
                <AlertStatus alert={alert} />
              </TableCell>
              <TableCell className="hidden sm:table-cell">
                <Moment value={key.first} />
              </TableCell>
              <TableCell className="hidden md:table-cell">
                <Moment value={key.last} />
              </TableCell>
              <TableCell className="text-right">
                {alert !== undefined && <AlertLink alert={alert} />}
              </TableCell>
            </TableRow>
          );
        })}
        {showAllState !== null && (
          <ShowAllRow {...showAllState} columnCount={Math.max(1, columns.length) + 4} noun="keys" />
        )}
      </TableBody>
    </Table>
  );
}

/** A kept cell as text: a string as it is, null as no value, anything else as its JSON. */
function cellText(cell: unknown): string {
  if (cell === null || cell === undefined) return NO_VALUE;
  return typeof cell === "string" ? cell : JSON.stringify(cell);
}

/** One line of the run rows table: a returned row, a run that shows none, or a run's note. */
type MatchEntry =
  | { kind: "row"; key: string; scheduledAt: string; row: MonitorMatchRowOutput }
  | {
      kind: "run";
      key: string;
      scheduledAt: string;
      retention: Exclude<MonitorMatchRetentionOutput, { kind: "kept" }>;
    }
  | { kind: "note"; key: string; scheduledAt: string; text: string };

/** What a run kept, as the API states it, as table lines: its rows, then a note of any it doesn't show. */
function runEntries(run: MonitorMatchRunOutput): MatchEntry[] {
  const { scheduled_at: scheduledAt, retention } = run;
  switch (retention.kind) {
    case "withheld":
    case "expired":
    case "not_kept":
      return [{ kind: "run", key: scheduledAt, scheduledAt, retention }];
    case "kept": {
      const rows = retention.rows.map(
        (row) =>
          ({
            kind: "row",
            key: `${scheduledAt}:${String(row.ordinal)}`,
            scheduledAt,
            row,
          }) as const,
      );
      const removed = retention.rows_kept - retention.rows.length;
      const notes = [
        ...(retention.rows_kept < retention.row_count
          ? [
              `The run returned ${formatCount(retention.row_count)} rows; it kept the first ${formatCount(retention.rows_kept)}.`,
            ]
          : []),
        ...(removed > 0 ? [`A purge removed ${formatCount(removed)} of its rows.`] : []),
      ];
      return [
        ...rows,
        ...notes.map(
          (text, i) =>
            ({ kind: "note", key: `${scheduledAt}:note${String(i)}`, scheduledAt, text }) as const,
        ),
      ];
    }
    default: {
      const unknown: never = retention;
      throw new Error(`cannot show monitor match run retention ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * Each run of a certified built-in monitor that returned rows, with the rows it kept, every
 * column, for the days they're kept, or why it shows none; for any other monitor, a note that its
 * runs keep none.
 */
function MonitorMatchRuns({
  monitorId,
  alerts,
}: {
  monitorId: string;
  alerts: readonly AlertOutput[];
}) {
  const matches = useInfiniteQuery(overviewMatchesOptions(monitorId));
  const loaded = {
    pages: matches.data?.pages.map((page) => page.data) ?? [],
    hasOlderPages: matches.hasNextPage,
    isLoadingOlder: matches.isFetchingNextPage,
    onLoadOlder: () => {
      // A failed page read shows in the warning beside the table's heading.
      void matches.fetchNextPage();
    },
  };
  switch (matches.status) {
    case "pending":
      return <TableSkeleton rows={3} />;
    case "error": {
      const failure = { ...failedPanel(matches), message: "Run rows didn't load." };
      if (matches.data === undefined)
        return (
          <p className="flex items-center gap-2 px-5 py-3 text-sm text-muted-foreground">
            <RefreshWarning
              failure={failure}
              means="The table lists each key without its other columns."
            />
            Run rows didn&apos;t load.
          </p>
        );
      // A failed refresh or older page keeps the rows already loaded, under its warning.
      return (
        <MatchRunsTable
          {...loaded}
          alerts={alerts}
          warning={<RefreshWarning failure={failure} />}
        />
      );
    }
    case "success":
      return <MatchRunsTable {...loaded} alerts={alerts} warning={null} />;
    default: {
      const unknown: never = matches;
      throw new Error(`cannot show monitor match runs ${JSON.stringify(unknown)}`);
    }
  }
}

/** The loaded pages of monitor match runs as one table, newest run first. */
function MatchRunsTable({
  pages,
  hasOlderPages,
  isLoadingOlder,
  onLoadOlder,
  alerts,
  warning,
}: {
  pages: readonly MonitorMatchHistoryOutput[];
  hasOlderPages: boolean;
  isLoadingOlder: boolean;
  onLoadOlder: () => void;
  alerts: readonly AlertOutput[];
  warning: ReactNode;
}) {
  const certification = pages[0]?.certification;
  const runs = pages.flatMap((page) => page.runs);
  const entries = runs.flatMap(runEntries);
  const { visible, showAllState } = useRowLimit(entries);
  if (certification?.kind !== "certified")
    return (
      <p className="flex items-center gap-2 px-5 py-3 text-sm text-muted-foreground">
        {warning}
        scry keeps no rows of your own SQL: each match keeps only its key.
      </p>
    );
  const { days_kept: daysKept, rows_kept_max: rowsKeptMax } = certification;
  if (entries.length === 0)
    return (
      <p className="flex items-center gap-2 px-5 py-3 text-sm text-muted-foreground">
        {warning}
        No run in the last {formatCount(daysKept)} days returned a row.
      </p>
    );
  // shortcut: one header from the newest kept run's columns; a re-certified plan's older runs with
  // other columns show their cells under it, until a plan change makes that worth a table each.
  const columns =
    runs.flatMap(({ retention }) => (retention.kind === "kept" ? [retention.columns] : []))[0] ??
    [];
  const columnCount = columns.length + 3;
  return (
    <>
      <h3 className="flex items-center gap-2 px-5 pt-4 pb-2 text-xs font-medium text-muted-foreground">
        Rows each run returned: the first {formatCount(rowsKeptMax)} of each, kept{" "}
        {formatCount(daysKept)} days
        {warning}
      </h3>
      <Table variant="ruled">
        <TableHeader>
          <TableRow>
            {/* The query's columns, as wide as their content; the first fills the rest. */}
            {columns.map(({ name }) => (
              <TableHead key={name}>{name}</TableHead>
            ))}
            <TableHead>Run</TableHead>
            <TableHead>State</TableHead>
            <TableHead className="text-right">Item</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {visible.map((entry) => {
            switch (entry.kind) {
              case "run": {
                const { retention } = entry;
                switch (retention.kind) {
                  case "withheld":
                    return (
                      <TableRow key={entry.key} level="warning">
                        <TableCell colSpan={columnCount}>
                          <span className="text-xs">
                            The run of <Moment value={entry.scheduledAt} /> returned{" "}
                            {countOf(retention.row_count, "row")} and kept none: a purge had been
                            running since <Moment value={retention.since} />.
                          </span>
                        </TableCell>
                      </TableRow>
                    );
                  case "expired":
                    return (
                      <TableRow key={entry.key}>
                        <TableCell colSpan={columnCount}>
                          <span className="text-xs text-muted-foreground">
                            The run of <Moment value={entry.scheduledAt} /> returned rows over{" "}
                            {formatCount(daysKept)} days ago; scry keeps a run&apos;s rows only that
                            long.
                          </span>
                        </TableCell>
                      </TableRow>
                    );
                  case "not_kept":
                    return (
                      <TableRow key={entry.key} level="warning">
                        <TableCell colSpan={columnCount}>
                          <span className="text-xs">
                            The run of <Moment value={entry.scheduledAt} /> returned rows it
                            didn&apos;t keep: writing them failed, or it ran before scry kept a
                            run&apos;s rows.
                          </span>
                        </TableCell>
                      </TableRow>
                    );
                  default: {
                    const unknown: never = retention;
                    throw new Error(
                      `cannot show monitor match run retention ${JSON.stringify(unknown)}`,
                    );
                  }
                }
              }
              case "note":
                return (
                  <TableRow key={entry.key}>
                    <TableCell colSpan={columnCount}>
                      <span className="text-xs text-muted-foreground">
                        The run of <Moment value={entry.scheduledAt} />: {entry.text}
                      </span>
                    </TableCell>
                  </TableRow>
                );
              case "row": {
                const alert = alerts.find(
                  ({ state }) => "alert_id" in state && state.alert_id === entry.row.alert_id,
                );
                return (
                  <TableRow key={entry.key} {...alertTint(alert)}>
                    {columns.map(({ name }, i) => (
                      <TableCell key={name}>
                        <TruncatedText className="max-w-80 font-mono text-xs">
                          {cellText(entry.row.cells[i])}
                        </TruncatedText>
                      </TableCell>
                    ))}
                    <TableCell>
                      <Moment value={entry.scheduledAt} />
                    </TableCell>
                    <TableCell>
                      <AlertStatus alert={alert} />
                    </TableCell>
                    <TableCell className="text-right">
                      {alert !== undefined && <AlertLink alert={alert} />}
                    </TableCell>
                  </TableRow>
                );
              }
              default: {
                const unknown: never = entry;
                throw new Error(`cannot show monitor match entry ${JSON.stringify(unknown)}`);
              }
            }
          })}
          {showAllState !== null && (
            <ShowAllRow {...showAllState} columnCount={columnCount} noun="rows" />
          )}
        </TableBody>
      </Table>
      {hasOlderPages && (
        <div className="px-5 py-2">
          <Button disabled={isLoadingOlder} onClick={onLoadOlder}>
            Load older runs with rows
          </Button>
        </div>
      )}
    </>
  );
}

/** Run and change records interleaved by their actual timestamps, newest first. */
function RunsTable({
  runs,
  changes,
}: {
  runs: readonly MonitorRunOutput[];
  changes: readonly MonitorChangeOutput[];
}) {
  const entries = [
    ...runs.map(
      (run) => ({ kind: "run", at: run.ran_at, key: `run:${run.scheduled_at}`, run }) as const,
    ),
    ...changes.map(
      (change) =>
        ({ kind: "change", at: change.changed_at, key: change.change_id, change }) as const,
    ),
  ];
  entries.sort((a, b) => Date.parse(b.at) - Date.parse(a.at) || a.key.localeCompare(b.key));
  const { visible, showAllState } = useRowLimit(entries);
  if (entries.length === 0)
    return (
      <p className="px-5 py-3 text-sm text-muted-foreground">
        No runs or changes have been returned for this monitor.
      </p>
    );
  return (
    <Table variant="ruled">
      <TableHeader>
        <TableRow>
          {/* Every column is as wide as its content; Details fills the rest. */}
          <TableHead>Time</TableHead>
          <TableHead>Status</TableHead>
          <TableHead className="hidden lg:table-cell">Range read</TableHead>
          <TableHead variant="numeric" className="hidden sm:table-cell">
            Groups
          </TableHead>
          <TableHead variant="numeric" className="hidden sm:table-cell">
            Duration
          </TableHead>
          <TableHead variant="numeric" className="hidden md:table-cell">
            Rows read
          </TableHead>
          <TableHead variant="numeric" className="hidden lg:table-cell">
            Bytes read
          </TableHead>
          <TableHead isFill>Details</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {visible.map((entry) => {
          if (entry.kind === "change")
            return (
              <TableRow key={entry.key}>
                <TableCell>
                  <Moment value={entry.at} />
                </TableCell>
                <TableCell>Changed</TableCell>
                <TableCell aria-hidden="true" className="hidden lg:table-cell" />
                <TableCell aria-hidden="true" className="hidden sm:table-cell" />
                <TableCell aria-hidden="true" className="hidden sm:table-cell" />
                <TableCell aria-hidden="true" className="hidden md:table-cell" />
                <TableCell aria-hidden="true" className="hidden lg:table-cell" />
                <TableCell>
                  <TruncatedText className="max-w-80">
                    {entry.change.actor}: {changeLabel(entry.change)}
                  </TruncatedText>
                </TableCell>
              </TableRow>
            );
          const { run } = entry;
          return (
            <TableRow
              key={entry.key}
              {...(run.status.kind === "ok" ? {} : { level: "critical" as const })}
            >
              <TableCell>
                <Moment value={run.ran_at} />
              </TableCell>
              <TableCell>
                <Status
                  level={run.status.kind === "ok" ? "healthy" : "critical"}
                  label={runStatusLabel(run.status)}
                />
              </TableCell>
              <TableCell className="hidden lg:table-cell">
                {/* Each moment shows its exact instant on hover. */}
                <span className="block truncate">
                  <Moment value={run.range_start} /> to <Moment value={run.range_end} />
                </span>
              </TableCell>
              <TableCell variant="numeric" className="hidden sm:table-cell">
                {formatCount(run.groups_returned)}
              </TableCell>
              <TableCell variant="numeric" className="hidden sm:table-cell">
                {run.read === null ? NO_VALUE : formatDuration(run.read.elapsed_ms)}
              </TableCell>
              <TableCell variant="numeric" className="hidden md:table-cell">
                {run.read === null ? NO_VALUE : formatCount(run.read.rows_read)}
              </TableCell>
              <TableCell variant="numeric" className="hidden lg:table-cell">
                {run.read === null ? NO_VALUE : formatValue(run.read.bytes_read, "bytes")}
              </TableCell>
              <TableCell>
                <TruncatedText className="max-w-80">{runDetail(run)}</TruncatedText>
              </TableCell>
            </TableRow>
          );
        })}
        {showAllState !== null && <ShowAllRow {...showAllState} columnCount={8} noun="records" />}
      </TableBody>
    </Table>
  );
}

function runStatusLabel(status: MonitorRunOutput["status"]): string {
  switch (status.kind) {
    case "ok":
      return "OK";
    case "query_failed":
      return "Query failed";
    case "rows_unfit":
      return "Rows unfit";
    case "write_failed":
      return "Write failed";
    default: {
      const unknown: never = status;
      throw new Error(`cannot name run status ${JSON.stringify(unknown)}`);
    }
  }
}

function runDetail(run: MonitorRunOutput): string {
  if ("error" in run.status) return run.status.error;
  if (run.status.kind === "write_failed") return "Alert write failed; the next run retries.";
  return `${formatCount(run.crossing.length)} crossing ${run.crossing.length === 1 ? "group" : "groups"}`;
}

interface OverviewHistoryProps {
  monitorId: string;
  kind: "matches" | "firings" | "runs";
  runs: readonly MonitorRunOutput[];
  changes: readonly MonitorChangeOutput[];
  alerts: readonly AlertOutput[];
}

/**
 * Returned matching keys with the rows runs kept, alert episodes, or interleaved runs and
 * changes.
 */
export function OverviewHistory({ monitorId, kind, runs, changes, alerts }: OverviewHistoryProps) {
  switch (kind) {
    case "matches":
      return (
        <>
          <MatchesTable runs={runs} alerts={alerts} />
          <MonitorMatchRuns monitorId={monitorId} alerts={alerts} />
        </>
      );
    case "firings":
      return <FiringsTable alerts={alerts} />;
    case "runs":
      return <RunsTable runs={runs} changes={changes} />;
    default: {
      const unknown: never = kind;
      throw new Error(`cannot show monitor history ${String(unknown)}`);
    }
  }
}
