import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { CSSProperties } from "react";
import { formatCount } from "#/components/charts/format";
import { HarnessMark } from "#/components/ui/harness-mark";
import { TruncatedText } from "#/components/ui/truncated-text";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { Panel } from "#/components/ui/panel";
import { SortableHeader, sortedRows, useColumnSort } from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import { Table, TableBody, TableCell, TableRow } from "#/components/ui/table";
import { queryPanelState } from "#/lib/query-panel-state";
import { HOUR_MS } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import { relativeAge } from "#/lib/relative-age";
import { errorGroupsOptions } from "#/lib/error-group-queries";
import { useHasShown } from "#/lib/has-shown";
import { HeadedSkeleton } from "#/components/headed-skeleton";

const ROW_COUNT = 6;

// A group whose last failure is this recent is still failing, so its row asks for action.
const ONGOING_MS = HOUR_MS;

/** A failure bar's width, which its `w-(--w)` class reads. */
interface BarStyle extends CSSProperties {
  "--w": string;
}

type FailureColumnKey = "title" | "failures" | "sessions" | "lastSeen";

// The title takes the width left by the counts. First shorten the failure bars, then drop
// Last seen so the group names still fit in Home's narrower column.
const FAILURE_COLUMNS = [
  { key: "title", label: "Group", isNumeric: false, className: "", isFill: true },
  {
    key: "failures",
    label: "Failures",
    isNumeric: true,
    className: "w-40 @max-[35rem]:w-24 @max-[23rem]:w-20",
  },
  { key: "sessions", label: "Sessions", isNumeric: true, className: "" },
  { key: "lastSeen", label: "Last seen", isNumeric: true, className: "" },
] as const satisfies ReadonlyArray<Column<FailureColumnKey>>;

interface FailuresBlockProps {
  timeWindow: TimeWindow;
  nowMs: number;
}

/**
 * The range's error groups worth acting on, most failures first, each a bar on one scale, opening
 * its representative failure's session. A group that failed in the last hour tints its row red
 * (web/DESIGN.md "Colour").
 */
export function FailuresBlock({ timeWindow, nowMs }: FailuresBlockProps) {
  const [ref, hasShown] = useHasShown();
  const groups = useQuery({
    ...errorGroupsOptions(timeWindow, nowMs, { isActionable: true }),
    enabled: hasShown,
  });
  const { sort, headerSort } = useColumnSort<FailureColumnKey>({
    initial: { key: "failures", direction: "descending" },
    columns: FAILURE_COLUMNS,
  });
  const rows = groups.data?.data.error_groups;
  // The groups with the most failures are the block's; the header sorts only those.
  const shown = rows
    ?.toSorted((a, b) => b.failure_count - a.failure_count || a.id.localeCompare(b.id))
    .slice(0, ROW_COUNT);
  const sorted =
    shown === undefined
      ? undefined
      : sortedRows(
          shown,
          (row) => {
            switch (sort.key) {
              case "title":
                return row.title;
              case "failures":
                return row.failure_count;
              case "sessions":
                return row.session_count;
              case "lastSeen":
                return Date.parse(row.last_seen_at);
              default: {
                const unknown: never = sort.key;
                throw new Error(`cannot sort failures by ${String(unknown)}`);
              }
            }
          },
          sort.direction,
        );
  const max = Math.max(1, ...(shown ?? []).map((row) => row.failure_count));
  return (
    <Panel
      ref={ref}
      title="Failures"
      state={queryPanelState(
        groups,
        rows !== undefined && rows.length === 0 ? "No actionable failures in this range" : null,
      )}
      emptySize="compact"
      skeleton={<HeadedSkeleton rows={5} />}
      body="flush"
      actions={
        <Link to="/tools" className="text-xs text-muted-foreground hover:text-foreground">
          {rows !== undefined && rows.length > ROW_COUNT ? `All ${rows.length} in Tools` : "Tools"}
        </Link>
      }
    >
      {sorted !== undefined && (
        <Table density="responsive" fold="last">
          <SortableHeader columns={FAILURE_COLUMNS} headerSort={headerSort} />
          <TableBody>
            {sorted.map((row) => {
              const bar: BarStyle = { "--w": `${String((row.failure_count / max) * 100)}%` };
              return (
                <TableRow
                  key={row.id}
                  className="relative"
                  {...(nowMs - Date.parse(row.last_seen_at) < ONGOING_MS
                    ? { level: "critical" as const }
                    : {})}
                >
                  <TableCell>
                    <span className="flex min-w-0 items-center gap-3">
                      <HarnessMark harness={row.harness} />
                      {/* The message template says more than the title, so the tip always opens. */}
                      <TruncatedText
                        render={
                          <Link
                            to="/sessions/$sessionId"
                            params={{ sessionId: row.representative.session_id }}
                          />
                        }
                        variant="row-link"
                        className="w-max max-w-72 shrink"
                        {...(row.message_template === null ? {} : { tip: row.message_template })}
                      >
                        {row.title}
                      </TruncatedText>
                    </span>
                  </TableCell>
                  {/* oxlint-disable-next-line jsx-a11y/control-has-associated-label -- the count is the cell's text, one span deeper than the rule looks */}
                  <TableCell variant="chart">
                    <span className="flex items-center gap-3">
                      <TruncatedText
                        className="relative z-1 h-1.5 flex-1 overflow-visible"
                        tip={
                          <>
                            <CardTitle>{row.title}</CardTitle>
                            <CardRow name="Failures">{formatCount(row.failure_count)}</CardRow>
                            <CardRow name="Sessions">{formatCount(row.session_count)}</CardRow>
                          </>
                        }
                      >
                        <span
                          aria-hidden="true"
                          className="block h-full w-(--w) bg-critical"
                          style={bar}
                        />
                      </TruncatedText>
                      <span className="w-8 text-right text-xs text-foreground">
                        {formatCount(row.failure_count)}
                      </span>
                    </span>
                  </TableCell>
                  <TableCell variant="numeric" tone="muted">
                    {formatCount(row.session_count)}
                  </TableCell>
                  <TableCell variant="numeric" tone="muted">
                    {relativeAge(nowMs - Date.parse(row.last_seen_at))}
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      )}
    </Panel>
  );
}
