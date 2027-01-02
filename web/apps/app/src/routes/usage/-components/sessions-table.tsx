import { cn } from "cn";
import { Link } from "@tanstack/react-router";
import { BillingKindsTip } from "#/components/billing-kinds-tip";
import { NO_VALUE, formatValue } from "#/components/charts/format";
import { SessionName } from "#/components/session-name";
import { HarnessMark } from "#/components/ui/harness-mark";
import { InfoTip } from "#/components/ui/info-tip";
import {
  NARROW_HIDDEN,
  PHONE_HIDDEN,
  SkeletonRows,
  SortableHeader,
  ColumnCell,
  sortedRows,
  useColumnSort,
} from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import {
  ROW_LINK,
  Table,
  TableBody,
  TableCell,
  TableEmpty,
  TableRow,
  magnitudeColor,
} from "#/components/ui/table";
import { TruncatedText } from "#/components/ui/truncated-text";
import { projectName } from "#/lib/project-name";
import { ModelName } from "./model-name";
import { SplitSpend } from "./split-spend";
import { SESSION_ROW_COUNT } from "./usage-queries";
import type { SessionRow } from "./usage-data";

type SessionColumnKey = "title" | "model" | "cwd" | "turns" | "tokens" | "spend";

// The session's title takes the width the fixed columns leave; a long folder is cut in its middle.
const SESSION_COLUMNS = [
  { key: "title", label: "Session", isNumeric: false, className: "", isFill: true },
  { key: "model", label: "Model", isNumeric: false, className: PHONE_HIDDEN },
  // The costliest sessions' API names each session's working folder, not its project.
  { key: "cwd", label: "Folder", isNumeric: false, className: PHONE_HIDDEN },
  { key: "turns", label: "Turns", isNumeric: true, className: NARROW_HIDDEN },
  {
    key: "tokens",
    label: "Tokens",
    isNumeric: true,
    className: NARROW_HIDDEN,
    info: (
      <InfoTip label="About tokens">
        The session&apos;s new tokens in the range: output, uncached input and cache writes. Cache
        reads count in Cache hit.
      </InfoTip>
    ),
  },
  { key: "spend", label: "Cost", isNumeric: true, className: "", info: <BillingKindsTip /> },
] as const satisfies ReadonlyArray<Column<SessionColumnKey>>;

interface SessionsTableProps {
  rows: readonly SessionRow[];
  isPending: boolean;
  /** The range in words after a noun, such as "in the last 7 days", for the empty line. */
  inRange: string;
}

/** The range's most expensive sessions, each a link to its page. */
export function SessionsTable({ rows, isPending, inRange }: SessionsTableProps) {
  const { sort, headerSort } = useColumnSort<SessionColumnKey>({
    initial: { key: "spend", direction: "descending" },
    columns: SESSION_COLUMNS,
  });
  const sorted = sortedRows(
    rows,
    // An unknown model sorts as the empty string, beside the named ones, not last as a missing
    // value does.
    (session) => (sort.key === "model" ? (session.model ?? "") : session[sort.key]),
    sort.direction,
  );
  // Cost tints by size within its column (web/DESIGN.md "Colour").
  const maxSpend = Math.max(0, ...rows.map((session) => session.spend));
  return (
    <>
      <Table scroll="page" aria-busy={isPending || undefined}>
        <SortableHeader columns={SESSION_COLUMNS} headerSort={headerSort} />
        <TableBody>
          {isPending && <SkeletonRows columns={SESSION_COLUMNS} count={SESSION_ROW_COUNT} />}
          {!isPending &&
            sorted.map((session) => (
              // The title's link covers the row, and the row passes on a click on the content raised
              // above it for a tooltip, so a click anywhere on it opens the session.
              <TableRow key={session.id}>
                <TableCell>
                  {/* The harness's logo leads the title, its name the link's for screen readers. */}
                  {session.isDeleted ? (
                    <span className="flex min-w-0 items-center gap-2 text-muted-foreground">
                      <HarnessMark harness={session.harness} />
                      <TruncatedText>{session.title}</TruncatedText>
                    </span>
                  ) : (
                    <Link
                      to="/sessions/$sessionId"
                      params={{ sessionId: session.id }}
                      className={cn(ROW_LINK, "flex min-w-0 items-center gap-2")}
                    >
                      <HarnessMark harness={session.harness} />
                      <TruncatedText>
                        <SessionName isPrompt={session.isPrompt}>{session.title}</SessionName>
                      </TruncatedText>
                    </Link>
                  )}
                </TableCell>
                <ColumnCell columns={SESSION_COLUMNS} column="model">
                  {/* Raised over the row's link, so its title shows on hover. */}
                  <span className="relative z-1 block">
                    <ModelName model={session.model} />
                  </span>
                </ColumnCell>
                <ColumnCell columns={SESSION_COLUMNS} column="cwd">
                  {session.cwd === null ? (
                    NO_VALUE
                  ) : (
                    // Raised over the row's link; the tip names the whole folder.
                    <TruncatedText className="relative z-1" tip={session.cwd}>
                      {projectName(session.cwd)}
                    </TruncatedText>
                  )}
                </ColumnCell>
                <ColumnCell columns={SESSION_COLUMNS} column="turns" variant="numeric">
                  {session.isDeleted ? NO_VALUE : formatValue(session.turns, "count")}
                </ColumnCell>
                <ColumnCell columns={SESSION_COLUMNS} column="tokens" variant="numeric">
                  {formatValue(session.tokens, "count")}
                </ColumnCell>
                <ColumnCell
                  columns={SESSION_COLUMNS}
                  column="spend"
                  variant="numeric"
                  tint={magnitudeColor(session.spend, maxSpend)}
                >
                  <SplitSpend
                    amounts={session.amounts}
                    previous={null}
                    note={
                      session.unpricedLines === 0
                        ? null
                        : `Leaves out ${formatValue(session.unpricedLines, "count")} unpriced call lines`
                    }
                  />
                </ColumnCell>
              </TableRow>
            ))}
        </TableBody>
      </Table>
      {!isPending && rows.length === 0 && <TableEmpty>No sessions {inRange}</TableEmpty>}
    </>
  );
}
