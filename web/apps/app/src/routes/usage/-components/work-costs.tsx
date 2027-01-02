import { cn } from "cn";
import type { WorkCostsOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { useRef, useState } from "react";
import { BillingKindsTip } from "#/components/billing-kinds-tip";
import { countOf, formatValue } from "#/components/charts/format";
import { Button } from "#/components/ui/button";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { LinkHost } from "#/components/ui/link-host";
import { Panel } from "#/components/ui/panel";
import { PanelError } from "#/components/ui/panel-error";
import { Sheet, SheetContent, SheetTitle } from "#/components/ui/sheet";
import {
  PHONE_HIDDEN,
  ColumnCell,
  ShowAllRow,
  SkeletonRows,
  SortableHeader,
  sortedRows,
  useColumnSort,
  useRowLimit,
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
import { basisAmount, dollarAmounts, useSpendBasis } from "#/lib/billing";
import type { BillingAmounts, SpendBasis } from "#/lib/billing";
import { useHasShown } from "#/lib/has-shown";
import { outsideLink } from "#/lib/outside-link";
import { failureOf, panelState } from "#/lib/refresh-failure";
import type { TimeWindow } from "#/lib/time-range";
import { SplitSpend } from "./split-spend";
import type { RankingWindow } from "./usage-queries";
import { workCostsOptions } from "./usage-queries";

type WorkCost = WorkCostsOutput["items"][number];
type WorkKind = WorkCost["kind"];
type RepositoryCost = Extract<WorkCost, { kind: "repository" }>;
type PullRequestCost = Extract<WorkCost, { kind: "pull_request" }>;

/** One group's cost over the range, ranked by the top bar's basis. */
export interface WorkRow<TGroup extends WorkCost = WorkCost> {
  /** Unique among one read's rows. */
  readonly id: string;
  /** The group as the API sent it: what it holds the calls of. */
  readonly group: TGroup;
  readonly sessions: number;
  readonly amounts: BillingAmounts;
  /** Its spend toward the ranking's basis, which the table sorts by. */
  readonly spend: number;
  readonly unpricedLines: number;
}

/** The work costs' groups of `kind`, ranked by `basis`, in the API's order. */
function workRows<TKind extends WorkKind>(
  costs: WorkCostsOutput,
  kind: TKind,
  basis: SpendBasis,
): Array<WorkRow<Extract<WorkCost, { kind: TKind }>>> {
  return costs.items
    .filter((group) => isOfKind(group, kind))
    .map((group) => {
      const amounts = dollarAmounts(group.cost_estimated_nano_usd);
      return {
        id: groupKey(group),
        group,
        sessions: group.session_count,
        amounts,
        spend: basisAmount(amounts, basis),
        unpricedLines: group.unpriced_line_count,
      };
    });
}

/** Whether `group` holds the calls of a `kind` group. */
function isOfKind<TKind extends WorkKind>(
  group: WorkCost,
  kind: TKind,
): group is Extract<WorkCost, { kind: TKind }> {
  return group.kind === kind;
}

/** A group's key among the groups of every read. */
function groupKey(group: WorkCost): string {
  switch (group.kind) {
    case "repository":
      return JSON.stringify([group.repository]);
    case "branch":
      return JSON.stringify([group.repository, group.branch]);
    case "pull_request":
      return group.pull_request.url;
    case "no_pull_request":
      return group.kind;
    default: {
      const unknown: never = group;
      throw new Error(`cannot key work group ${JSON.stringify(unknown)}`);
    }
  }
}

/** A project identity's `owner/name`: its path after the host. */
function repositoryPath(repository: string): string {
  return repository.slice(repository.indexOf("/") + 1);
}

/** A repository row's name as it reads, or null for calls with none. */
function repositoryText(row: WorkRow<RepositoryCost>): string | null {
  return row.group.repository === null ? null : repositoryPath(row.group.repository);
}

/** A row's cost cell: its money toward the top bar's basis, tinted by size within the column. */
function CostCell({
  columns,
  row,
  maxSpend,
}: {
  columns: ReadonlyArray<Column<string>>;
  row: WorkRow;
  maxSpend: number;
}) {
  return (
    <ColumnCell
      columns={columns}
      column="spend"
      variant="numeric"
      tint={magnitudeColor(row.spend, maxSpend)}
    >
      <SplitSpend
        amounts={row.amounts}
        previous={null}
        note={
          row.unpricedLines === 0
            ? null
            : `Leaves out ${countOf(row.unpricedLines, "unpriced call line")}`
        }
      />
    </ColumnCell>
  );
}

type RepositoryColumnKey = "repository" | "sessions" | "spend";

const REPOSITORY_COLUMNS = [
  { key: "repository", label: "Repository", isNumeric: false, className: "", isFill: true },
  { key: "sessions", label: "Sessions", isNumeric: true, className: PHONE_HIDDEN },
  { key: "spend", label: "Cost", isNumeric: true, className: "", info: <BillingKindsTip /> },
] as const satisfies ReadonlyArray<Column<RepositoryColumnKey>>;

interface RepositoryCostsPanelProps {
  /** The count and interval of the page's figures: undefined while they load, null once they failed. */
  rankings: RankingWindow | null | undefined;
  timeWindow: TimeWindow;
  nowMs: number;
  /** The range in words after a noun, such as "in the last 7 days", for the empty line. */
  inRange: string;
  isPageStale: boolean;
}

/**
 * The range's costliest repositories, each opening a sheet of its branches and pull requests. Each
 * call counts once, so the rows, with the one of calls that name no repository, add up to the
 * range's cost. It reads once it shows.
 */
export function RepositoryCostsPanel({
  rankings,
  timeWindow,
  nowMs,
  inRange,
  isPageStale,
}: RepositoryCostsPanelProps) {
  const basis = useSpendBasis();
  const [ref, hasShown] = useHasShown();
  const [openRepository, setOpenRepository] = useState<string | null>(null);
  const read = useQuery({
    ...workCostsOptions(timeWindow, nowMs, { grouping: "repository", basis, window: rankings }),
    enabled: hasShown && rankings !== undefined,
  });
  const rows = read.data === undefined ? [] : workRows(read.data.data, "repository", basis);
  const { sort, headerSort } = useColumnSort<RepositoryColumnKey>({
    initial: { key: "spend", direction: "descending" },
    columns: REPOSITORY_COLUMNS,
  });
  const sorted = sortedRows(
    rows,
    (row) => (sort.key === "repository" ? repositoryText(row) : row[sort.key]),
    sort.direction,
  );
  const { visible, showAllState } = useRowLimit(sorted, { view: basis });
  // Cost tints by size within its column (web/DESIGN.md "Colour").
  const maxSpend = Math.max(0, ...rows.map((row) => row.spend));
  const isPending = read.data === undefined;
  return (
    <Panel
      ref={ref}
      title="Cost by repository"
      info={
        <InfoTip label="About cost by repository">
          Each model call counts under its session&apos;s repository; a subagent&apos;s calls count
          under the session that started it. Open a repository for its branches and pull requests.
        </InfoTip>
      }
      body="flush"
      state={panelState(failureOf([read]), { isPageStale })}
    >
      <Table scroll="page" aria-busy={isPending || undefined}>
        <SortableHeader columns={REPOSITORY_COLUMNS} headerSort={headerSort} />
        <TableBody>
          {isPending && <SkeletonRows columns={REPOSITORY_COLUMNS} count={5} />}
          {visible.map((row) => (
            <TableRow
              key={row.id}
              aria-current={
                row.group.repository !== null && row.group.repository === openRepository
              }
            >
              <TableCell>
                {row.group.repository === null ? (
                  <span className="text-muted-foreground">No repository</span>
                ) : (
                  <button
                    type="button"
                    className={cn(ROW_LINK, "text-left")}
                    title={row.group.repository}
                    onClick={() => setOpenRepository(row.group.repository)}
                  >
                    {repositoryPath(row.group.repository)}
                  </button>
                )}
              </TableCell>
              <ColumnCell columns={REPOSITORY_COLUMNS} column="sessions" variant="numeric">
                {formatValue(row.sessions, "count")}
              </ColumnCell>
              <CostCell columns={REPOSITORY_COLUMNS} row={row} maxSpend={maxSpend} />
            </TableRow>
          ))}
          {showAllState !== null && (
            <ShowAllRow
              {...showAllState}
              columnCount={REPOSITORY_COLUMNS.length}
              noun="repositories"
            />
          )}
        </TableBody>
      </Table>
      {!isPending && rows.length === 0 && <TableEmpty>No calls {inRange}</TableEmpty>}
      {openRepository !== null && (
        <RepositorySheet
          rankings={rankings}
          repository={openRepository}
          timeWindow={timeWindow}
          nowMs={nowMs}
          basis={basis}
          onClose={() => setOpenRepository(null)}
        />
      )}
    </Panel>
  );
}

type BranchColumnKey = "branch" | "sessions" | "spend";

const BRANCH_COLUMNS = [
  {
    key: "branch",
    label: "Branch and pull requests",
    isNumeric: false,
    className: "",
    isFill: true,
  },
  { key: "sessions", label: "Sessions", isNumeric: true, className: PHONE_HIDDEN },
  { key: "spend", label: "Cost", isNumeric: true, className: "", info: <BillingKindsTip /> },
] as const satisfies ReadonlyArray<Column<BranchColumnKey>>;

interface RepositorySheetProps {
  rankings: RankingWindow | null | undefined;
  repository: string;
  timeWindow: TimeWindow;
  nowMs: number;
  basis: SpendBasis;
  onClose: () => void;
}

/**
 * One repository's cost by branch over the range, each branch's pull requests under it: a call on
 * the branch counts toward the first pull request the branch led to at or after it, else its newest.
 * Pull requests nest under branches only while both reads hold rows of one refresh: a failed
 * refresh keeps the rows shown without them, and so does a refresh whose two reads land apart. A
 * cut read says what it left out.
 */
function RepositorySheet({
  rankings,
  repository,
  timeWindow,
  nowMs,
  basis,
  onClose,
}: RepositorySheetProps) {
  // Focus opens on the header, so a sort button doesn't open ringed.
  const headerRef = useRef<HTMLDivElement>(null);
  const branchRead = useQuery(
    workCostsOptions(timeWindow, nowMs, {
      grouping: "branch",
      basis,
      repository,
      window: rankings,
    }),
  );
  const pullRequestRead = useQuery(
    workCostsOptions(timeWindow, nowMs, {
      grouping: "pull_request",
      basis,
      repository,
      window: rankings,
    }),
  );
  const failure = failureOf([branchRead, pullRequestRead]);
  // A failed refresh keeps the rows shown under a warning; a read that never loaded is the error row.
  const hasStaleRows = failure !== null && failure.lastGoodTime !== null;
  // A read whose last refresh failed may hold rows of an older span than the other's, so pull
  // requests nest under branches only once both refresh. A refetch clears `failureReason` as it
  // starts, while `status` stays "error" until it succeeds.
  const canNest = [branchRead, pullRequestRead].every(
    (read) => read.status !== "error" && read.failureReason === null,
  );
  // A read keeps its rows until its own refresh lands, so while one read has refreshed and the
  // other hasn't, their rows are of different spans. Hiding the pull requests then is an exception
  // to web/STYLE.md Query 3: nested rows of two spans would put a pull request under the wrong
  // branch, or above its branch's cost.
  const canShowPullRequests = canNest && branchRead.isFetching === pullRequestRead.isFetching;
  const branches =
    branchRead.data === undefined ? [] : workRows(branchRead.data.data, "branch", basis);
  // The calls that led to no pull request are their branch's alone, so they aren't a row.
  const pullRequests =
    pullRequestRead.data === undefined || !canShowPullRequests
      ? []
      : workRows(pullRequestRead.data.data, "pull_request", basis);
  const { sort, headerSort } = useColumnSort<BranchColumnKey>({
    initial: { key: "spend", direction: "descending" },
    columns: BRANCH_COLUMNS,
  });
  // Branches sort; each one's pull requests stay under it in cost order.
  const sortedBranches = sortedRows(
    branches,
    (row) => (sort.key === "branch" ? row.group.branch : row[sort.key]),
    sort.direction,
  );
  const maxSpend = Math.max(0, ...branches.map((row) => row.spend));
  const isPending = branchRead.data === undefined || pullRequestRead.data === undefined;
  const caveats = [
    ...(branchRead.data?.data.is_truncated === true
      ? [
          `Shows the costliest ${formatValue(branches.length, "count")} branches; the rest, and their pull requests, are left out.`,
        ]
      : []),
    ...(pullRequestRead.data?.data.is_truncated === true && canShowPullRequests
      ? ["Shows the costliest pull requests only, so a branch can list fewer than it led to."]
      : []),
    ...(hasStaleRows
      ? [`Couldn't refresh: ${failure.message} Showing data from ${failure.lastGoodTime}.`]
      : []),
    ...(!isPending && !canNest
      ? ["Pull requests are left out until they refresh with their branches."]
      : []),
  ];
  return (
    <Sheet
      open
      onOpenChange={(isOpen) => {
        if (!isOpen) onClose();
      }}
    >
      <SheetContent className="sm:data-[side=right]:w-150" initialFocus={headerRef}>
        <div
          ref={headerRef}
          tabIndex={-1}
          className="flex shrink-0 flex-col gap-0.5 border-b border-line py-2.5 pr-11 pl-4 outline-none"
        >
          <div className="flex min-w-0 items-center gap-3">
            <SheetTitle title={repository}>{repositoryPath(repository)}</SheetTitle>
            {caveats.length > 0 && (
              <span className="-mx-1.5 flex">
                <WarningTip
                  message={caveats}
                  action={hasStaleRows && <Button onClick={failure.onRetry}>Retry</Button>}
                />
              </span>
            )}
          </div>
          <p className="text-xs text-muted-foreground">Cost by branch and pull request</p>
        </div>
        {failure !== null && !hasStaleRows ? (
          <PanelError
            message={failure.message}
            detail={failure.detail}
            lastGoodTime={null}
            onRetry={failure.onRetry}
          />
        ) : (
          <Table aria-busy={isPending || undefined}>
            <SortableHeader columns={BRANCH_COLUMNS} headerSort={headerSort} />
            <TableBody>
              {isPending && <SkeletonRows columns={BRANCH_COLUMNS} count={6} />}
              {!isPending &&
                sortedBranches.flatMap((branch) => [
                  <TableRow key={branch.id}>
                    <TableCell>
                      {branch.group.branch === null ? (
                        <span className="text-muted-foreground">No branch</span>
                      ) : (
                        <TruncatedText className="font-mono text-xs">
                          {branch.group.branch}
                        </TruncatedText>
                      )}
                    </TableCell>
                    <ColumnCell columns={BRANCH_COLUMNS} column="sessions" variant="numeric">
                      {formatValue(branch.sessions, "count")}
                    </ColumnCell>
                    <CostCell columns={BRANCH_COLUMNS} row={branch} maxSpend={maxSpend} />
                  </TableRow>,
                  ...pullRequests
                    .filter((row) => row.group.branch === branch.group.branch)
                    .map((row) => <PullRequestRow key={row.id} row={row} maxSpend={maxSpend} />),
                ])}
            </TableBody>
          </Table>
        )}
      </SheetContent>
    </Sheet>
  );
}

/** A pull request under its branch: its number and title, linked to its page. */
function PullRequestRow({ row, maxSpend }: { row: WorkRow<PullRequestCost>; maxSpend: number }) {
  const { pull_request: pullRequest } = row.group;
  const label = `#${String(pullRequest.number)} ${pullRequest.title ?? pullRequest.url}`;
  const opened = outsideLink(pullRequest.url);
  return (
    <TableRow>
      <TableCell>
        {opened === null ? (
          <TruncatedText className="pl-4 text-muted-foreground">{label}</TruncatedText>
        ) : (
          <a
            href={opened.href}
            target="_blank"
            rel="noreferrer"
            aria-label={label}
            className="flex min-w-0 pl-4 text-muted-foreground hover:text-foreground hover:underline"
          >
            <TruncatedText
              tip={
                <>
                  {label}
                  <LinkHost host={opened.host} />
                </>
              }
            >
              {label}
            </TruncatedText>
          </a>
        )}
      </TableCell>
      <ColumnCell columns={BRANCH_COLUMNS} column="sessions" variant="numeric">
        {formatValue(row.sessions, "count")}
      </ColumnCell>
      <CostCell columns={BRANCH_COLUMNS} row={row} maxSpend={maxSpend} />
    </TableRow>
  );
}
