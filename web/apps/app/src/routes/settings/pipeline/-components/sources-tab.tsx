import { CardTitle } from "#/components/ui/hover-card";
import { DAY_MS } from "#/lib/time-range";
import { sparkBars } from "#/components/charts/spark-labels";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { SkeletonRows } from "#/components/ui/skeleton";
import { Link } from "@tanstack/react-router";
import { cn } from "cn";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import CircleDashedIcon from "lucide-react/icons/circle-dashed";
import CircleCheckIcon from "lucide-react/icons/circle-check";
import CircleXIcon from "lucide-react/icons/circle-x";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import { useState } from "react";
import type { ComponentProps } from "react";
import { NO_VALUE, countOf, formatCount, formatMonthDay } from "#/components/charts/format";
import { sumOf } from "#/components/charts/series";
import { Spark } from "#/components/charts/spark";
import { HarnessBadge } from "#/components/ui/harness-badge";
import { ContextNumber } from "#/components/ui/context-number";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import type { PipelineLagOutput } from "@scry/api/model";
import { Panel } from "#/components/ui/panel";
import { Status } from "#/components/ui/status";
import type { PanelState } from "#/components/ui/panel";
import {
  ROW_LINK,
  magnitudeColor,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import type { Harness } from "#/lib/harness";
import { CheckCell } from "./check-cell";
import { LastReceived } from "./last-received";
import { CONNECTORS_NAME, versionSinceMs } from "./outcome-history";
import type { OutcomeHistories } from "./outcome-history";
import { SOURCES_RANGE_DAYS } from "./pipeline-queries";
import { UNKNOWN_STREAM } from "./record-accounting";
import { SourcePanel } from "./source-panel";
import { ROLE_ORDER, sourceName } from "./source-cell";
import { checkLabel, isProblem, newerVersion, streamOwner } from "./source-checks";
import type { StreamCheck, StreamGroup, StreamRow } from "./source-checks";

const CHECK_MARKS = {
  losing: { Icon: CircleXIcon, className: "text-critical", iconClassName: "" },
  quiet: { Icon: TriangleAlertIcon, className: "text-fg-1", iconClassName: "text-warning" },
  listening: { Icon: CircleDashedIcon, className: "text-muted-foreground", iconClassName: "" },
  working: {
    Icon: CircleCheckIcon,
    className: "text-fg-1",
    iconClassName: "text-muted-foreground",
  },
} as const satisfies Record<
  StreamCheck["status"],
  { Icon: typeof CircleCheckIcon; className: string; iconClassName: string }
>;

/** `streams` in light order, with streams of no known role after them, by name. */
function lightOrder(streams: readonly StreamRow[]): StreamRow[] {
  const rank = (row: StreamRow) => {
    const index = row.stream === null ? -1 : ROLE_ORDER.indexOf(sourceName(row.stream));
    return index === -1 ? ROLE_ORDER.length : index;
  };
  const ordered = [...streams];
  ordered.sort((a, b) => rank(a) - rank(b) || (a.stream ?? "").localeCompare(b.stream ?? ""));
  return ordered;
}

/** Each stream's readable role and recorded check, with its exact identity on hover. */
function Lights({ streams }: { streams: readonly StreamRow[] }) {
  return (
    <span className="inline-flex items-center gap-2.5">
      {lightOrder(streams).map(({ stream, check }) => {
        const name = `${stream ?? UNKNOWN_STREAM}: ${checkLabel(check)}`;
        const { Icon, className, iconClassName } = CHECK_MARKS[check.status];
        return (
          <Tooltip key={stream ?? UNKNOWN_STREAM}>
            <TooltipTrigger render={<span className="inline-flex items-center gap-1 text-xs" />}>
              <span
                aria-hidden="true"
                className={cn("inline-flex items-center gap-1.5", className)}
              >
                <Icon className={cn("size-3.5 shrink-0", iconClassName)} />
                {stream === null ? "Unknown" : sourceName(stream)}
              </span>
              <span className="sr-only">{name}</span>
            </TooltipTrigger>
            <TooltipContent>
              <CardTitle>{stream ?? UNKNOWN_STREAM}</CardTitle>
              {checkLabel(check)}
            </TooltipContent>
          </Tooltip>
        );
      })}
    </span>
  );
}

/**
 * The served buckets of the range's sparkline, the measure in cobalt; each bar reads its stretch of
 * time and records on hover, `times` the buckets' starts.
 */
function SourceSpark({
  id,
  values,
  times,
  ink,
}: {
  id: string;
  values: readonly number[];
  times: readonly number[];
  ink: "fg-1" | "fg-3";
}) {
  const bars = sparkBars([{ id, values }], times, {
    noun: "records",
    spanMs: SOURCES_RANGE_DAYS * DAY_MS,
  });
  return (
    <Spark
      series={bars.series}
      labels={bars.labels}
      colorBy="accent"
      neutralInk={ink}
      shape="bars"
      className="ml-auto h-4.5 w-full min-w-24"
    />
  );
}

/** Each served bucket's records summed over `streams`. */
function bucketTotals(streams: readonly StreamRow[]): number[] {
  const bucketCount = Math.max(0, ...streams.map((row) => row.bucketRecords.length));
  return Array.from({ length: bucketCount }, (_, bucket) =>
    sumOf(streams.map((row) => row.bucketRecords[bucket] ?? 0)),
  );
}

/** The newest version any of `streams` has records from; null with none. */
function newestVersion(streams: readonly StreamRow[]): string | null {
  let newest: string | null = null;
  for (const row of streams) newest = newerVersion(newest, row.version);
  return newest;
}

/**
 * A group's streams summed up in one status: how many need a look, else how many work and listen.
 */
function GroupSummary({ streams }: { streams: readonly StreamRow[] }) {
  const problems = streams.filter((row) => isProblem(row.check));
  if (problems.length > 0) {
    const isLosing = problems.some((row) => row.check.status === "losing");
    return (
      <Status level={isLosing ? "critical" : "warning"} label={`${problems.length} need a look`} />
    );
  }
  const listeningCount = streams.filter((row) => row.check.status === "listening").length;
  return (
    <Status
      level="healthy"
      label={
        listeningCount === 0
          ? `${streams.length} working`
          : `${streams.length - listeningCount} working, ${listeningCount} listening`
      }
    />
  );
}

/** A group's name: a harness's badge, or the connectors. */
function GroupName({ harness }: { harness: Harness | null }) {
  return harness === null ? CONNECTORS_NAME : <HarnessBadge harness={harness} />;
}

/** A version in tabular figures, or a dash for none, and the day it first appeared when known. */
function VersionText({ version, since }: { version: string | null; since?: string | undefined }) {
  return (
    <span className="text-xs whitespace-nowrap">
      <span className="text-fg-1 tabular-nums">{version ?? NO_VALUE}</span>
      {since !== undefined && <span className="text-muted-foreground"> since {since}</span>}
    </span>
  );
}

/** The day `row`'s version first appeared in the range, as its panel says it; undefined if unknown. */
function versionSince(histories: OutcomeHistories | null, row: StreamRow): string | undefined {
  if (histories === null || row.version === null) return undefined;
  const sinceMs = versionSinceMs(histories, { stream: row.stream, harnessVersion: row.version });
  return sinceMs === null ? undefined : formatMonthDay(sinceMs, histories.bucket.time_zone);
}

/**
 * A harness's row, which folds its streams' rows in and out, and those rows while open, each
 * opening its stream's panel.
 */
function GroupRows({
  group,
  isOpen,
  onToggle,
  selectedStream,
  isPanelOpen,
  nowMs,
  histories,
  recordsMax,
}: {
  group: StreamGroup;
  isOpen: boolean;
  onToggle: () => void;
  selectedStream: string | null;
  /** Whether a stream's panel takes the room beside the table, which its trend and version give up. */
  isPanelOpen: boolean;
  nowMs: number;
  /** The records over time, which date each stream's version; null until they load. */
  histories: OutcomeHistories | null;
  /** The most records any row of the table shows, which scales each Records cell's tint. */
  recordsMax: number;
}) {
  const sideClassName = isPanelOpen ? "hidden" : "max-[1100px]:hidden";
  const { harness, streams } = group;
  const rowTimes = streams.flatMap((row) => row.newestMs ?? []);
  const groupRecords = sumOf(streams.map((row) => row.records));
  return (
    <>
      <TableRow>
        <TableCell>
          <button
            type="button"
            aria-expanded={isOpen}
            onClick={onToggle}
            className="inline-flex items-center gap-2 font-medium hover:text-foreground"
          >
            <ChevronRightIcon
              aria-hidden="true"
              className={cn(
                "size-3.5 shrink-0 text-muted-foreground transition-transform",
                isOpen && "rotate-90",
              )}
            />
            <GroupName harness={harness} />
          </button>
        </TableCell>
        <TableCell>
          {/* A phone has no room for a light per stream, so one line sums them up. */}
          <span className="max-[760px]:hidden">
            <Lights streams={streams} />
          </span>
          <span className="hidden max-[760px]:inline">
            <GroupSummary streams={streams} />
          </span>
        </TableCell>
        <TableCell variant="numeric" className="max-[760px]:hidden">
          <LastReceived
            newestMs={rowTimes.length === 0 ? null : Math.max(...rowTimes)}
            nowMs={nowMs}
          />
        </TableCell>
        <TableCell variant="numeric" tint={magnitudeColor(groupRecords, recordsMax)}>
          {groupRecords.toLocaleString()}
        </TableCell>
        <TableCell variant="chart" className={sideClassName}>
          <SourceSpark
            id={harness ?? CONNECTORS_NAME}
            values={bucketTotals(streams)}
            times={histories?.times ?? []}
            ink="fg-1"
          />
        </TableCell>
        <TableCell variant="numeric" className={sideClassName}>
          <VersionText version={newestVersion(streams)} />
        </TableCell>
      </TableRow>
      {isOpen &&
        streams.map((row) => {
          const { stream } = row;
          return (
            <TableRow
              key={stream ?? UNKNOWN_STREAM}
              isSelected={stream !== null && stream === selectedStream}
              className="relative"
              // A stream losing records, or not received in a while, needs a look.
              {...(row.check.status === "losing" ? { level: "critical" as const } : {})}
              {...(row.check.status === "quiet" ? { level: "warning" as const } : {})}
            >
              <TableCell>
                {/* Under its harness's name, past the chevron; records that name no stream open nothing. */}
                <span className="ml-6.5 flex text-fg-1">
                  {stream === null ? (
                    <span className="font-mono text-xs">{UNKNOWN_STREAM}</span>
                  ) : (
                    <Link
                      from="/settings/pipeline/"
                      to="."
                      search={(previous) => ({ ...previous, tab: "sources", source: stream })}
                      aria-label={
                        sourceName(stream) === stream ? stream : `${sourceName(stream)} (${stream})`
                      }
                      className={ROW_LINK}
                    >
                      <span>{sourceName(stream)}</span>
                      {sourceName(stream) !== stream && <span className="sr-only">{stream}</span>}
                    </Link>
                  )}
                </span>
              </TableCell>
              <TableCell>
                <CheckCell check={row.check} />
              </TableCell>
              <TableCell variant="numeric" className="max-[760px]:hidden">
                <LastReceived newestMs={row.newestMs} nowMs={nowMs} />
              </TableCell>
              <TableCell variant="numeric" tint={magnitudeColor(row.records, recordsMax)}>
                {row.records.toLocaleString()}
              </TableCell>
              <TableCell variant="chart" className={sideClassName}>
                <SourceSpark
                  id={stream ?? UNKNOWN_STREAM}
                  values={row.bucketRecords}
                  times={histories?.times ?? []}
                  ink="fg-3"
                />
              </TableCell>
              <TableCell variant="numeric" className={sideClassName}>
                <VersionText version={row.version} since={versionSince(histories, row)} />
              </TableCell>
            </TableRow>
          );
        })}
    </>
  );
}

/**
 * What the header says of `groups`: how many harnesses, how many connectors by their streams'
 * owners, and how their streams are.
 */
function groupsSub(groups: readonly StreamGroup[]): string {
  const streams = groups.flatMap((group) => group.streams);
  const countOfStatus = (status: StreamCheck["status"]) =>
    streams.filter((row) => row.check.status === status).length;
  const losingCount = countOfStatus("losing");
  const harnessCount = groups.filter((group) => group.harness !== null).length;
  const connectorStreams = groups.find((group) => group.harness === null)?.streams ?? [];
  const connectors = new Set(connectorStreams.flatMap((row) => streamOwner(row.stream) ?? []));
  return `${formatCount(harnessCount)} ${harnessCount === 1 ? "harness" : "harnesses"} and ${countOf(connectors.size, "connector")}: ${countOf(losingCount, "source")} ${losingCount === 1 ? "loses" : "lose"} records, ${formatCount(countOfStatus("quiet"))} not received in a while, ${formatCount(countOfStatus("listening"))} listening`;
}

/**
 * Each read the lag couldn't make: a raw table's newest rows, and a cursor's row count, which the
 * rows behind leave out.
 */
function LagReadErrors({ lag }: { lag: PipelineLagOutput }) {
  const errors = [
    ...lag.freshness_errors.map(
      ({ table, error }) =>
        `Couldn't read ${table}, so last received times may be older than they are, and no stream reads as not received in a while: ${error}`,
    ),
    ...lag.cursors.flatMap(({ consumer, version, pass, table, rows_error }) =>
      rows_error === null
        ? []
        : [
            `Couldn't count how far ${consumer}${version === null ? "" : ` v${version}`} (${pass}) on ${table} is behind, so the rows behind leave it out: ${rows_error}`,
          ],
    ),
  ];
  return errors.length === 0 ? null : <WarningTip message={errors} />;
}

interface SourcesTabProps {
  /** Each harness's streams over the last 7 days, and the connectors'; null until they load. */
  groups: readonly StreamGroup[] | null;
  /** The records over time the groups are made of, which the open stream's panel charts. */
  histories: OutcomeHistories | null;
  outcomesQuery: ComponentProps<typeof SourcePanel>["outcomesQuery"];
  lag: ComponentProps<typeof SourcePanel>["lag"];
  /** The stream whose panel is open; null for none. */
  selectedStream: string | null;
  onClosePanel: () => void;
  state: PanelState;
  /** When the lag's newest rows were read, which each age is measured from, in epoch ms. */
  nowMs: number;
}

/**
 * The Sources tab: one row per harness with a light per stream it sends, and the connectors' row,
 * each folding out its streams' rows with their check, newest row, records and version over the
 * last 7 days. A row holding a problem, or the stream whose panel is open, opens folded out until
 * the reader folds it. A stream's row opens its panel beside the table, under it where the window
 * is narrow.
 */
export function SourcesTab({
  groups,
  histories,
  outcomesQuery,
  lag,
  selectedStream,
  onClosePanel,
  state,
  nowMs,
}: SourcesTabProps) {
  // The rows the reader folded in or out, by harness; the rest follow whether they hold a problem.
  const [folds, setFolds] = useState<ReadonlyMap<string | null, boolean>>(new Map());
  const selected = groups
    ?.flatMap(({ harness, streams }) =>
      streams.flatMap((row) =>
        row.stream !== null && row.stream === selectedStream
          ? [{ harness, stream: row.stream, row }]
          : [],
      ),
    )
    .at(0);
  // A stream's panel beside the table takes the room of each row's trend and version.
  const isPanelOpen = selected !== undefined && histories !== null;
  const sideClassName = isPanelOpen ? "hidden" : "max-[1100px]:hidden";
  // One scale for the column: a harness's total, so its streams' tints read as its parts.
  const recordsMax = Math.max(
    0,
    ...(groups ?? []).map((group) => sumOf(group.streams.map((row) => row.records))),
  );
  return (
    <div className="flex flex-col section-gap min-[1101px]:flex-row">
      <div className="min-w-0 flex-1">
        <Panel
          title="Sources"
          {...(groups === null || groups.length === 0 ? {} : { sub: groupsSub(groups) })}
          // The one number that says the pipeline is behind, summed over every cursor.
          {...(lag === null
            ? {}
            : {
                context: (
                  <>
                    <ContextNumber>{lag.lag_rows.toLocaleString()}</ContextNumber>{" "}
                    {lag.lag_rows === 1 ? "row" : "rows"} behind
                  </>
                ),
              })}
          state={state}
          // The table's header and one row per harness and the connectors.
          skeleton={
            <>
              <div aria-hidden="true" className="head-rule h-8" />
              <SkeletonRows rows={3} />
            </>
          }
          body="flush"
          info={
            <>
              <InfoTip label="About sources">
                Sources group by harness and stream, since scry doesn&apos;t yet store which config
                folder a record came from. Not received in a while: no row for 15 minutes while its
                harness&apos;s session log has one.
              </InfoTip>
              {lag !== null && <LagReadErrors lag={lag} />}
            </>
          }
        >
          {groups !== null && (
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Source</TableHead>
                  {/* Every column is as wide as its content, the trend a fixed width; the checks fill the rest. */}
                  <TableHead isFill>Check</TableHead>
                  <TableHead variant="numeric" className="max-[760px]:hidden">
                    Last received
                  </TableHead>
                  <TableHead variant="numeric">Records</TableHead>
                  <TableHead variant="numeric" className={cn("w-32", sideClassName)}>
                    {SOURCES_RANGE_DAYS} days
                  </TableHead>
                  <TableHead variant="numeric" className={sideClassName}>
                    Version
                  </TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {groups.map((group) => {
                  // A row holding a problem, or the stream whose panel is open, opens folded out.
                  const isOpen =
                    folds.get(group.harness) ??
                    group.streams.some(
                      (row) =>
                        isProblem(row.check) ||
                        (selectedStream !== null && row.stream === selectedStream),
                    );
                  return (
                    <GroupRows
                      key={group.harness ?? CONNECTORS_NAME}
                      group={group}
                      isOpen={isOpen}
                      onToggle={() => {
                        setFolds((previous) => new Map(previous).set(group.harness, !isOpen));
                      }}
                      selectedStream={selectedStream}
                      isPanelOpen={isPanelOpen}
                      nowMs={nowMs}
                      histories={histories}
                      recordsMax={recordsMax}
                    />
                  );
                })}
              </TableBody>
            </Table>
          )}
        </Panel>
      </div>
      {isPanelOpen && (
        <SourcePanel
          key={selected.stream}
          harness={selected.harness}
          stream={selected.stream}
          row={selected.row}
          histories={histories}
          outcomesQuery={outcomesQuery}
          lag={lag}
          nowMs={nowMs}
          onClose={onClosePanel}
        />
      )}
    </div>
  );
}
