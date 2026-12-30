import { TruncatedText } from "#/components/ui/truncated-text";
import { Link } from "@tanstack/react-router";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import { NO_VALUE, formatDateTime } from "#/components/charts/format";
import { Status } from "#/components/ui/status";
import { ROW_LINK, Table, TableBody, TableCell, TableRow } from "#/components/ui/table";
import type { PipelineTab } from "./pipeline-queries";
import type { LookItem, LookOccurrence, LookTarget } from "./record-accounting";
import { SourceCell } from "./source-cell";

/** A target on this page, rather than a monitor's own. */
type PageTarget = Exclude<LookTarget, { opens: "monitor" }>;

/** The URL search a row of this page's sets: its tab, and the source it opens when it names one. */
function targetSearch(target: PageTarget): { tab: PipelineTab; source: string | undefined } {
  switch (target.opens) {
    case "source":
      return { tab: "sources", source: target.stream };
    case "tab":
      return { tab: target.tab, source: undefined };
    default: {
      const unknown: never = target;
      throw new Error(`cannot open look target ${JSON.stringify(unknown)}`);
    }
  }
}

/** An item's link, which covers its row: to its tab or source on this page, or to its monitor. */
function LookLink({ item }: { item: LookItem }) {
  const props = {
    // Rows of one kind of loss differ only in their source and detail, which the name carries.
    "aria-label": `${item.label}, ${item.source}: ${item.detail}`,
    className: ROW_LINK,
    children: (
      <Status level={item.severity === "loss" ? "critical" : "warning"} label={item.label} />
    ),
  };
  const { target } = item;
  if (target.opens === "monitor") {
    return <Link to="/monitors/$monitorId" params={{ monitorId: target.monitorId }} {...props} />;
  }
  return (
    <Link
      from="/settings/pipeline/"
      to="."
      search={(previous) => ({ ...previous, ...targetSearch(target) })}
      {...props}
    />
  );
}

interface LookTimeProps {
  when: LookOccurrence;
  /** The range's words, such as "last 7 days", which a check that spans the range names. */
  range: string;
  timeZone: string;
}

/** An item's time: its last occurrence, or the range for a check that spans it. */
function LookTime({ when, range, timeZone }: LookTimeProps) {
  switch (when.occurrence) {
    case "last":
      return (
        <time dateTime={new Date(when.ms).toISOString()}>{formatDateTime(when.ms, timeZone)}</time>
      );
    case "range":
      return range;
    case "unknown":
      return NO_VALUE;
    default: {
      const unknown: never = when;
      throw new Error(`cannot word look time ${JSON.stringify(unknown)}`);
    }
  }
}

interface LookListProps {
  items: readonly LookItem[];
  /** Whether a source's panel takes the room beside the page, which the where column gives up. */
  isSourceOpen: boolean;
  range: string;
  timeZone: string;
}

/** The list's groups in order: what drops records from core first, then what to check. */
const LOOK_GROUPS = [
  { severity: "loss", title: "Lose records from core" },
  { severity: "gap", title: "To check" },
] as const satisfies ReadonlyArray<{ severity: LookItem["severity"]; title: string }>;

/**
 * The losses and gaps of the range under a heading row per group, losses first, each on one line:
 * its level and name, where it happened, its detail, when it last happened and a chevron; a row
 * opens what it names. The name and source columns are as wide as their longest entry, so the
 * details start at one x and get the rest of the row.
 */
export function LookList({ items, isSourceOpen, range, timeZone }: LookListProps) {
  return (
    <Table>
      <TableBody>
        {LOOK_GROUPS.flatMap(({ severity, title }) => {
          const groupItems = items.filter((item) => item.severity === severity);
          if (groupItems.length === 0) return [];
          return [
            <TableRow key={`group:${severity}`}>
              {/* A full row tall, so its rules sit a row apart. */}
              <TableCell colSpan={5}>
                <span className="text-xs font-medium text-muted-foreground">{title}</span>
                <span className="ml-2 text-xs text-fg-3 tabular-nums">{groupItems.length}</span>
              </TableCell>
            </TableRow>,
            ...groupItems.map((item) => (
              <TableRow
                key={item.key}
                className="relative"
                level={item.severity === "loss" ? "critical" : "warning"}
              >
                <TableCell className="w-px">
                  <LookLink item={item} />
                </TableCell>
                <TableCell className={isSourceOpen ? "hidden" : "w-px max-[1100px]:hidden"}>
                  <SourceCell harness={item.harness} source={item.source} />
                </TableCell>
                {/* One line per item, as the list is a summary; the whole detail shows on hover, so it sits above the row's link, which still takes its clicks. */}
                <TableCell className="w-full max-w-0">
                  <TruncatedText className="relative z-1 text-fg-1">{item.detail}</TruncatedText>
                </TableCell>
                <TableCell variant="numeric" className="max-[760px]:hidden">
                  <span className="text-muted-foreground">
                    <LookTime when={item.when} range={range} timeZone={timeZone} />
                  </span>
                </TableCell>
                <TableCell className="w-px">
                  <ChevronRightIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />
                </TableCell>
              </TableRow>
            )),
          ];
        })}
      </TableBody>
    </Table>
  );
}
