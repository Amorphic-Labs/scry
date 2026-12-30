import { TruncatedText } from "#/components/ui/truncated-text";
import CircleXIcon from "lucide-react/icons/circle-x";
import InfoIcon from "lucide-react/icons/info";
import { cn } from "cn";
import { Fragment } from "react";
import type { CSSProperties } from "react";
import { formatCount, formatShare } from "#/components/charts/format";
import { CardDivider, CardRow, CardTitle } from "#/components/ui/hover-card";
import { PanelBody } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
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
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import type { Coverage } from "./record-coverage";
import {
  LOST_OUTCOMES,
  OUTCOMES,
  OUTCOME_NAMES,
  UNKNOWN_STREAM,
  UNREADABLE_KIND,
  isLost,
  receivedCount,
} from "./record-accounting";
import type { KindCounts, LostOutcome, Outcome } from "./record-accounting";
import { RecordsChart } from "./records-chart";
import { SourceCell } from "./source-cell";

/** A count in full, the panel's zeros muted, as the kind table reads them. */
function CountText({ count }: { count: number }) {
  return count === 0 ? <span className="text-fg-3">0</span> : <>{count.toLocaleString()}</>;
}

/** A count of records lost from core: a red mark before it, so a loss stands out of its column. */
function LossText({ count }: { count: number }) {
  if (count === 0) return <CountText count={count} />;
  return (
    <span className="inline-flex items-center gap-1 text-foreground">
      <CircleXIcon aria-hidden="true" className="size-3 text-critical" />
      {count.toLocaleString()}
    </span>
  );
}

/** A part's size in a kind's outcome bar, as its `flex-(--part-size)` class reads it. */
interface PartStyle extends CSSProperties {
  "--part-size": number;
}

/** The outcome bar's parts: each part's name, fill and the outcomes whose records it adds up. */
const OUTCOME_PARTS = [
  { key: "mapped", name: OUTCOME_NAMES.mapped, fill: "bg-fg-3", of: ["mapped", "duplicate"] },
  { key: "skipped", name: OUTCOME_NAMES.skipped, fill: "bg-line-3", of: ["skipped"] },
  { key: "lost", name: "Lost from core", fill: "bg-critical", of: LOST_OUTCOMES },
] as const;

/** A kind's lost records by the outcome that lost them, such as `41 unmapped, 3 oversized`. */
function lossBreakdown(counts: KindCounts["counts"]): string {
  return LOST_OUTCOMES.filter((outcome) => counts[outcome] > 0)
    .map((outcome) => `${formatCount(counts[outcome])} ${OUTCOME_NAMES[outcome].toLowerCase()}`)
    .join(", ");
}

/**
 * A kind's received records as a bar: mapped, skipped by rule, then lost from core in red; on
 * hover its card reads each part's records and share (web/DESIGN.md "Hover cards").
 */
function OutcomeBar({ kind, counts }: { kind: string; counts: KindCounts["counts"] }) {
  const received = receivedCount(counts);
  const parts = OUTCOME_PARTS.map((part) => ({
    ...part,
    size: part.of.reduce((sum, outcome) => sum + counts[outcome], 0),
  }));
  return (
    <Tooltip>
      {/* The row's height is the trigger, so the 6px bar is easy to hover. */}
      <TooltipTrigger render={<span />} className="ml-auto flex h-8 w-full min-w-22 items-center">
        <span aria-hidden="true" className="flex h-1.5 w-full gap-px overflow-hidden">
          {parts
            .filter((part) => part.size > 0)
            .map((part) => {
              // A small part keeps a sliver, so a loss never disappears from the bar.
              const style: PartStyle = { "--part-size": Math.max(part.size / received, 0.03) };
              return (
                <i
                  key={part.key}
                  className={cn("block h-full flex-(--part-size)", part.fill)}
                  style={style}
                />
              );
            })}
        </span>
      </TooltipTrigger>
      <TooltipContent>
        <CardTitle>{kind}</CardTitle>
        {parts.map((part) => (
          <CardRow
            key={part.key}
            name={part.name}
            swatch={<i aria-hidden="true" className={cn("block size-2", part.fill)} />}
            // Oversized records are lost without a rule or a parse failing, so the loss names them.
            {...(part.key === "lost" && counts.oversized > 0
              ? { detail: lossBreakdown(counts) }
              : {})}
          >
            {part.size.toLocaleString()}
            <span className="ml-2 text-muted-foreground">
              {formatShare(received === 0 ? 0 : part.size / received)}
            </span>
          </CardRow>
        ))}
        <CardDivider>
          <CardRow name="Received">{received.toLocaleString()}</CardRow>
        </CardDivider>
      </TooltipContent>
    </Tooltip>
  );
}

interface KindTableProps {
  kinds: readonly KindCounts[];
  /** The counts of every kind together. */
  totals: KindCounts["counts"];
}

/**
 * Each record kind's counts per outcome, with the received total first, grouped under the stream
 * that sent them, over a row of every kind's `totals`.
 */
function KindTable({ kinds, totals }: KindTableProps) {
  const streams = [...new Set(kinds.map((kind) => kind.stream))];
  // The losses are each the point of the table, so each takes a red tint scaled within its
  // column; Received stays plain, its size read off the outcome bar.
  const lossMax = (outcome: LostOutcome) =>
    Math.max(0, ...kinds.map((kind) => kind.counts[outcome]));
  const tintOf = (outcome: Outcome, count: number) =>
    isLost(outcome) ? magnitudeColor(count, lossMax(outcome), "critical") : undefined;
  return (
    <Table variant="ruled">
      <TableHeader>
        <TableRow>
          {/* Every column is as wide as its content, the outcome bar a fixed width; the kind fills the rest. */}
          <TableHead isFill>Record kind</TableHead>
          <TableHead variant="numeric">Received</TableHead>
          {OUTCOMES.map((outcome) => (
            <TableHead key={outcome} variant="numeric">
              {OUTCOME_NAMES[outcome]}
            </TableHead>
          ))}
          <TableHead variant="numeric" className="w-32 max-sm:hidden">
            <span className="ml-4">Outcome</span>
          </TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {streams.map((stream) => {
          const streamKinds = kinds.filter((kind) => kind.stream === stream);
          return (
            <Fragment key={stream ?? UNKNOWN_STREAM}>
              <TableRow>
                {/* A full row tall, so its rules sit a row apart. */}
                <TableCell colSpan={OUTCOMES.length + 3}>
                  <span className="text-xs font-medium text-fg-1">
                    <SourceCell
                      harness={streamKinds[0]?.harness ?? null}
                      source={stream ?? UNKNOWN_STREAM}
                    />
                  </span>
                </TableCell>
              </TableRow>
              {streamKinds.map((kind) => (
                <TableRow key={kind.key}>
                  <TableCell className="max-w-72">
                    <span className="flex min-w-0 items-baseline gap-2 text-xs text-fg-1">
                      {/* The record kind is an id, in mono; its version reads as figures. */}
                      <TruncatedText className="font-mono">
                        {kind.recordKind ?? UNREADABLE_KIND}
                      </TruncatedText>
                      {kind.harnessVersion !== null && (
                        <span className="shrink-0 text-muted-foreground tabular-nums">
                          {kind.harnessVersion}
                        </span>
                      )}
                    </span>
                  </TableCell>
                  <TableCell variant="numeric">
                    <CountText count={receivedCount(kind.counts)} />
                  </TableCell>
                  {OUTCOMES.map((outcome) => (
                    <TableCell
                      key={outcome}
                      variant="numeric"
                      tint={tintOf(outcome, kind.counts[outcome])}
                    >
                      {isLost(outcome) ? (
                        <LossText count={kind.counts[outcome]} />
                      ) : (
                        <CountText count={kind.counts[outcome]} />
                      )}
                    </TableCell>
                  ))}
                  <TableCell variant="chart" className="max-sm:hidden">
                    <OutcomeBar kind={kind.recordKind ?? UNREADABLE_KIND} counts={kind.counts} />
                  </TableCell>
                </TableRow>
              ))}
            </Fragment>
          );
        })}
      </TableBody>
      {/* The section's edge closes the totals, so their row draws no rule of its own under it. */}
      <TableFooter bottom="seam">
        <TableRow>
          <TableCell>All kinds</TableCell>
          <TableCell variant="numeric">{receivedCount(totals).toLocaleString()}</TableCell>
          {OUTCOMES.map((outcome) => (
            <TableCell key={outcome} variant="numeric">
              {totals[outcome].toLocaleString()}
            </TableCell>
          ))}
          {/* oxlint-disable-next-line jsx-a11y/control-has-associated-label -- an empty spacer cell under the bars, not a control */}
          <TableCell className="max-sm:hidden" />
        </TableRow>
      </TableFooter>
    </Table>
  );
}

interface RecordsTabProps {
  kinds: readonly KindCounts[];
  /** The counts of every kind together. */
  totals: KindCounts["counts"];
  state: PanelState;
  /** How much of the range the record counts cover; null until the counts and the lag load. */
  coverage: Coverage | null;
}

/** The Records tab: the accounting chart over the record kinds' table, in one card. */
export function RecordsTab({ kinds, totals, state, coverage }: RecordsTabProps) {
  return (
    <RecordsChart>
      <PanelBody title="the record kinds" state={state} body="flush">
        <KindTable kinds={kinds} totals={totals} />
      </PanelBody>
      {coverage?.extent === "partial" && kinds.length > 0 && (
        <p className="flex min-h-11 items-center gap-1.5 px-5 text-xs text-muted-foreground">
          <InfoIcon aria-hidden="true" className="size-3.5 shrink-0" />
          {`Counted ${coverage.sincePhrase}, when scry began counting records; nothing before then is counted.`}
        </p>
      )}
    </RecordsChart>
  );
}
