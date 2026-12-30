import type { MetricQueryError, MetricQueryResult } from "@scry/api/endpoints/metrics/metrics";
import type { CursorLagOutput, MetricResponseOutput, PipelineLagOutput } from "@scry/api/model";
import type { UseQueryResult } from "@tanstack/react-query";
import XIcon from "lucide-react/icons/x";
import { useEffect, useLayoutEffect, useRef } from "react";
import { NO_VALUE, formatCount, formatMonthDay } from "#/components/charts/format";
import { sumOf } from "#/components/charts/series";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import { Button } from "#/components/ui/button";
import { FactGrid } from "#/components/ui/fact-grid";
import { Section } from "#/components/ui/section";
import { PanelError } from "#/components/ui/panel-error";
import { Skeleton } from "#/components/ui/skeleton";
import { ShowAllRow, useRowLimit } from "#/components/ui/sortable-table";
import {
  magnitudeColor,
  Table,
  TableBody,
  TableCell,
  TableFooter,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import type { Harness } from "#/lib/harness";
import { dimensionOf, valuesOf } from "#/lib/metric-pages";
import { failedPanel } from "#/lib/refresh-failure";
import { bucketPhrase, rangePhrase } from "#/lib/time-range";
import { CheckCell } from "./check-cell";
import { LastReceived } from "./last-received";
import { versionMarks, versionSinceMs } from "./outcome-history";
import type { OutcomeHistories } from "./outcome-history";
import { SourceCell, StreamNames } from "./source-cell";
import { SOURCES_RANGE, checkDetail } from "./source-checks";
import type { StreamRow } from "./source-checks";
import {
  OUTCOMES,
  OUTCOME_NAMES,
  UNREADABLE_KIND,
  kindCounts,
  lostCount,
  outcomeTotals,
  receivedCount,
} from "./record-accounting";

interface SourcePanelProps {
  /** The harness that sends the stream; null for a connector's. */
  harness: Harness | null;
  stream: string;
  row: StreamRow;
  /** The Sources tab's records over time, of which the stream's are charted. */
  histories: OutcomeHistories;
  outcomesQuery: UseQueryResult<MetricQueryResult, MetricQueryError>;
  /** Current runtime readers and their shared scan cursors; null until the lag loads. */
  lag: PipelineLagOutput | null;
  /** When the lag's newest rows were read, which the last received age is measured from. */
  nowMs: number;
  onClose: () => void;
}

/**
 * One stream beside the Sources table: its check and what it found, when it last received a
 * record, its records over the last 7 days and those lost from core, its newest harness version and
 * its first version bucket, captured kind totals, current runtime readers and shared scan state.
 * Escape closes it.
 */
export function SourcePanel({
  harness,
  stream,
  row,
  histories,
  outcomesQuery,
  lag,
  nowMs,
  onClose,
}: SourcePanelProps) {
  const panelRef = useRef<HTMLElement>(null);
  // A layout effect's cleanup runs while the panel is still in the document, so the focus inside it
  // is still there to hand back; a passive one runs after focus has fallen to the body.
  useLayoutEffect(() => {
    const panel = panelRef.current;
    const previousFocus = document.activeElement;
    if (globalThis.matchMedia("(width > 1100px)").matches) {
      panel?.scrollIntoView({ block: "nearest" });
    } else {
      panel?.querySelector<HTMLButtonElement>("button")?.focus();
    }
    return () => {
      if (
        panel?.contains(document.activeElement) === true &&
        previousFocus instanceof HTMLElement &&
        previousFocus.isConnected
      )
        previousFocus.focus();
    };
  }, []);
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented) onClose();
    };
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [onClose]);

  const { times, bucket } = histories;
  const streamHistories = {
    times,
    bucket,
    histories: histories.histories.filter((history) => history.stream === stream),
  };
  const lostRecords = row.check.status === "losing" ? lostCount(row.check) : 0;
  const sinceMs =
    row.version === null
      ? null
      : versionSinceMs(histories, { stream, harnessVersion: row.version });
  const inputs =
    lag === null ? null : lag.normalizer_inputs.filter((input) => input.streams.includes(stream));
  const { visible: visibleInputs, showAllState: inputsShowAll } = useRowLimit(inputs ?? []);

  return (
    <aside
      ref={panelRef}
      aria-label={stream}
      className="fixed inset-x-0 top-11 bottom-0 z-40 flex min-w-0 flex-col overflow-clip border-t border-border bg-background min-[1101px]:sticky min-[1101px]:top-22 min-[1101px]:z-auto min-[1101px]:max-h-sticky-panel min-[1101px]:w-115 min-[1101px]:shrink-0 min-[1101px]:grow-0 min-[1101px]:border-t-0 min-[1101px]:bg-card"
    >
      <header className="section-head">
        <h2 className="min-w-0 truncate section-title">
          <SourceCell harness={harness} source={stream} />
        </h2>
        <Button
          variant="ghost"
          size="icon"
          aria-label="Close source"
          // The glyph, not the hover box, ends on the content edge.
          className="-mr-1.5 ml-auto"
          onClick={onClose}
        >
          <XIcon aria-hidden="true" />
        </Button>
      </header>
      <div className="min-h-0 overflow-y-auto overscroll-contain">
        <p className="flex items-baseline gap-3 px-5 py-(--section-head-gap) text-xs">
          <CheckCell check={row.check} />
          <span className="text-muted-foreground">{checkDetail(row.check, harness)}</span>
        </p>
        <FactGrid
          columns={3}
          facts={[
            {
              label: "Last received",
              value: <LastReceived newestMs={row.newestMs} nowMs={nowMs} />,
              isData: true,
            },
            { label: "Records", value: row.records.toLocaleString(), isData: true },
            { label: "Lost from core", value: lostRecords.toLocaleString(), isData: true },
            {
              label: "Harness version",
              value:
                row.version === null ? (
                  NO_VALUE
                ) : (
                  <>
                    {row.version}
                    {sinceMs !== null && (
                      <span className="text-muted-foreground">
                        {" "}
                        since {formatMonthDay(sinceMs, bucket.time_zone)}
                      </span>
                    )}
                  </>
                ),
              isData: true,
            },
          ]}
        />
        <Section title={`Volume, records ${bucketPhrase(bucket)}`} body="padded">
          {row.records === 0 ? (
            <p className="text-xs text-muted-foreground">No records in the {SOURCES_RANGE}.</p>
          ) : (
            <TimeSeriesChart
              label={`${stream} records`}
              state={{
                status: "success",
                data: {
                  times,
                  bucket,
                  series: [
                    {
                      id: harness ?? "connectors",
                      name: "Records",
                      values: times.map((_, index) =>
                        sumOf(streamHistories.histories.map(({ records }) => records[index] ?? 0)),
                      ),
                    },
                  ],
                },
              }}
              emptyMessage={`No records in the ${SOURCES_RANGE}`}
              unit="count"
              colorBy="accent"
              events={versionMarks(streamHistories)}
            />
          )}
        </Section>
        <Section title={`Record kinds, ${SOURCES_RANGE}`} body="flush">
          <SourceOutcomes query={outcomesQuery} timeZone={bucket.time_zone} />
        </Section>
        <Section title="Current normalizer inputs" body="flush">
          <p className="px-5 pb-4 text-xs text-muted-foreground">
            Runtime readers configured now. Scan state is shared across their inputs.
          </p>
          {inputs === null && (
            <p className="px-5 pb-4 text-xs text-muted-foreground">Normalizer inputs unknown.</p>
          )}
          {inputs !== null && inputs.length > 0 && lag !== null && (
            <Table>
              <TableBody>
                {visibleInputs.map((input) => (
                  <TableRow
                    key={JSON.stringify([
                      input.id,
                      input.version,
                      input.table,
                      input.scan_consumer,
                      input.scan_version,
                    ])}
                  >
                    <TableCell className="break-all whitespace-normal">
                      <div className="py-2 text-xs">
                        <p className="font-mono">
                          {input.id} v{input.version}
                        </p>
                        <p className="text-muted-foreground">Input: {input.table}</p>
                        <p className="text-muted-foreground">
                          Streams: <StreamNames streams={input.streams} />
                        </p>
                        <p className="text-muted-foreground">
                          Shared scan: {input.scan_consumer}
                          {input.scan_version === null ? "" : ` v${input.scan_version}`}
                        </p>
                        <SharedScan
                          cursor={lag.cursors.find(
                            (cursor) =>
                              cursor.consumer === input.scan_consumer &&
                              cursor.version === input.scan_version &&
                              cursor.table === input.table &&
                              cursor.pass === "live",
                          )}
                        />
                      </div>
                    </TableCell>
                  </TableRow>
                ))}
                {inputsShowAll !== null && (
                  <ShowAllRow {...inputsShowAll} columnCount={1} noun="normalizer inputs" />
                )}
              </TableBody>
            </Table>
          )}
          {inputs?.length === 0 && (
            <p className="px-5 pb-4 text-xs text-muted-foreground">
              No current normalizer declares this stream.
            </p>
          )}
        </Section>
      </div>
    </aside>
  );
}

interface SharedScanProps {
  cursor: CursorLagOutput | undefined;
}

function SharedScan({ cursor }: SharedScanProps) {
  if (cursor === undefined) return <p>Shared scan state unknown.</p>;
  return (
    <>
      <p>
        {cursor.rows === null
          ? `Shared scan lag unknown: ${cursor.rows_error ?? "row count unavailable"}`
          : `${formatCount(cursor.rows)} rows behind in shared scan`}
      </p>
      {cursor.last_error !== null && (
        <p className="text-critical">Shared scan failed: {cursor.last_error}</p>
      )}
    </>
  );
}

interface SourceOutcomesProps {
  query: SourcePanelProps["outcomesQuery"];
  timeZone: string;
}

function SourceOutcomes({ query, timeZone }: SourceOutcomesProps) {
  switch (query.status) {
    case "pending":
      return (
        <output className="block px-5 pb-4">
          <span className="sr-only">Loading source record kinds</span>
          <Skeleton className="h-20 w-full" />
        </output>
      );
    case "error":
      return (
        <>
          <PanelError {...failedPanel(query)} />
          {query.data !== undefined && (
            <SourceCounts response={query.data.data} timeZone={timeZone} />
          )}
        </>
      );
    case "success":
      return <SourceCounts response={query.data.data} timeZone={timeZone} />;
    default: {
      const unknown: never = query;
      throw new Error(`cannot render source outcomes ${JSON.stringify(unknown)}`);
    }
  }
}

interface SourceCountsProps {
  response: MetricResponseOutput;
  timeZone: string;
}

function SourceCounts({ response, timeZone }: SourceCountsProps) {
  const kinds = kindCounts(response);
  const totals = outcomeTotals(kinds);
  const skipped = response.series.filter(
    (series) => dimensionOf(response, series, "outcome") === "skipped",
  );
  const { visible: visibleKinds, showAllState: kindsShowAll } = useRowLimit(kinds);
  const receivedMax = Math.max(0, ...kinds.map((kind) => receivedCount(kind.counts)));
  const { visible: visibleSkips, showAllState: skipsShowAll } = useRowLimit(skipped);
  return (
    <>
      <p className="px-5 pb-4 text-xs text-muted-foreground">
        {rangePhrase(
          {
            kind: "absolute",
            startMs: Date.parse(response.from),
            durationMs: Date.parse(response.to) - Date.parse(response.from),
          },
          timeZone,
        )}{" "}
        ({timeZone}, end excluded)
      </p>
      {kinds.length === 0 ? (
        <p className="px-5 pb-4 text-xs text-muted-foreground">No records counted in this range.</p>
      ) : (
        <>
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Record kind / version</TableHead>
                <TableHead variant="numeric">Received / outcomes</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {visibleKinds.map((kind) => (
                <TableRow key={kind.key}>
                  <TableCell className="wrap-break-word whitespace-normal">
                    <SourceCell
                      harness={kind.harness}
                      source={kind.recordKind ?? UNREADABLE_KIND}
                    />
                    <p className="text-muted-foreground">
                      {kind.harnessVersion ?? "Unknown version"}
                    </p>
                  </TableCell>
                  <TableCell
                    variant="numeric"
                    tint={magnitudeColor(receivedCount(kind.counts), receivedMax)}
                  >
                    <p>{formatCount(receivedCount(kind.counts))}</p>
                    {OUTCOMES.filter((outcome) => kind.counts[outcome] > 0).map((outcome) => (
                      <p key={outcome} className="text-muted-foreground">
                        {OUTCOME_NAMES[outcome]}: {formatCount(kind.counts[outcome])}
                      </p>
                    ))}
                  </TableCell>
                </TableRow>
              ))}
              {kindsShowAll !== null && (
                <ShowAllRow {...kindsShowAll} columnCount={2} noun="kind totals" />
              )}
            </TableBody>
            <TableFooter>
              <TableRow>
                <TableCell>All kinds</TableCell>
                <TableCell variant="numeric">
                  <p>{formatCount(receivedCount(totals))}</p>
                  {OUTCOMES.filter((outcome) => totals[outcome] > 0).map((outcome) => (
                    <p key={outcome} className="text-muted-foreground">
                      {OUTCOME_NAMES[outcome]}: {formatCount(totals[outcome])}
                    </p>
                  ))}
                </TableCell>
              </TableRow>
            </TableFooter>
          </Table>
          {skipped.length > 0 && (
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Skip rule / kind / version</TableHead>
                  <TableHead variant="numeric">Records</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {visibleSkips.map((series) => {
                  const count = valuesOf(response, series, "records")[0];
                  return (
                    <TableRow key={JSON.stringify(series.dimensions)}>
                      <TableCell className="wrap-break-word whitespace-normal">
                        <p>{dimensionOf(response, series, "skip_rule") ?? "Unknown skip rule"}</p>
                        <p className="text-muted-foreground">
                          {dimensionOf(response, series, "record_kind") ?? UNREADABLE_KIND},{" "}
                          {dimensionOf(response, series, "harness_version") ?? "Unknown version"}
                        </p>
                      </TableCell>
                      <TableCell variant="numeric">
                        {count === undefined || count === null ? NO_VALUE : formatCount(count)}
                      </TableCell>
                    </TableRow>
                  );
                })}
                {skipsShowAll !== null && (
                  <ShowAllRow {...skipsShowAll} columnCount={2} noun="skip totals" />
                )}
              </TableBody>
            </Table>
          )}
        </>
      )}
    </>
  );
}
