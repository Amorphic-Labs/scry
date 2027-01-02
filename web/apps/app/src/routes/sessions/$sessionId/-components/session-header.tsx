import { folderName } from "#/lib/folder-name";
import { surfaceName } from "#/lib/surface-name";
import { sessionName } from "#/lib/session-name";
import type {
  GetSessionQueryError,
  GetSessionQueryResult,
} from "@scry/api/endpoints/sessions/sessions";
import type { ReplayStallOutput, SessionDetailOutput, TokenCountsOutput } from "@scry/api/model";
import { useUncounted } from "@scry/api/endpoints/pipeline-health/pipeline-health";
import type { UseQueryResult } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { cn } from "cn";
import BotIcon from "lucide-react/icons/bot";
import CornerLeftUpIcon from "lucide-react/icons/corner-left-up";
import LayersIcon from "lucide-react/icons/layers";
import { seriesColor } from "#/components/charts/palette";
import { CategoryBarsChart } from "#/components/charts/category-bars-chart";
import { Spark } from "#/components/charts/spark";
import { CardDivider, CardNote, CardRow, CardTitle } from "#/components/ui/hover-card";
import { MoneySplit } from "#/components/ui/money-split";
import { Popover, PopoverClose, PopoverContent, PopoverTrigger } from "#/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { TruncatedText } from "#/components/ui/truncated-text";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import { useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import {
  NO_VALUE,
  countOf,
  formatDuration,
  formatShare,
  formatValue,
} from "#/components/charts/format";
import { Badge } from "#/components/ui/badge";
import { Button } from "#/components/ui/button";
import { HarnessBadge } from "#/components/ui/harness-badge";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { PanelError } from "#/components/ui/panel-error";
import { Skeleton } from "#/components/ui/skeleton";
import { TruncatedPath } from "#/components/ui/truncated-path";
import {
  BILLING_NAMES,
  SPEND_BASIS_EMPTY_PHRASES,
  SPEND_BASIS_NAMES,
  SPEND_BASIS_PHRASES,
  moneyText,
  NANO_USD_PER_USD,
  basisAmount,
  dollarAmounts,
  isBasisKind,
  spendText,
  useSpendBasis,
} from "#/lib/billing";
import type { BillingAmounts } from "#/lib/billing";
import { harnessName, isHarness } from "#/lib/harness";
import { failedPanel } from "#/lib/refresh-failure";
import { sessionUncountedParams, uncountedLine } from "#/lib/uncounted";
import { ModelList } from "#/routes/sessions/-components/model-list";
import { PullRequestLinks } from "#/routes/sessions/-components/pull-request-links";
import {
  hasOnlyRunTree,
  sessionState,
  tokenTotal,
} from "#/routes/sessions/-components/session-list";
import { SessionStatus } from "#/routes/sessions/-components/session-status";
import {
  Moment,
  momentText,
  spanDurationText,
  spanEndText,
  treeDurationText,
} from "#/routes/sessions/-components/session-time";
import { SessionName } from "#/components/session-name";
import { UncountedSheet } from "#/components/uncounted-sheet";
import { isUnpriced, spendReading } from "#/components/spend-amount";
import { inputTokens, tokenKinds } from "./session-steps";
import { TokenMix, largestKindNote } from "#/components/viz/token-mix";

type DetailQuery = UseQueryResult<GetSessionQueryResult, GetSessionQueryError>;

interface SwatchStyle extends CSSProperties {
  "--fill": string;
}

interface SessionHeaderProps {
  sessionId: string;
  detail: DetailQuery;
  /** The parent session's title, from the session's tree; null for a root or while it loads. */
  parentTitle: string | null;
  /** The tab bar under the header. */
  tabs: ReactNode;
  /** Receives the element at the tab bar's right end, where the open tab puts its controls. */
  tabActionsRef: (element: HTMLElement | null) => void;
  /** Complete recorded turn costs in order; null while incomplete or unavailable. */
  turnCosts: ReadonlyArray<number | null> | null;
  firstErrorId: string | null;
  onOpenStep: (stepId: string) => void;
  /** Starter counts from the complete recorded turn population. */
  turnStarters: { person: number; harness: number; unknown: number } | null;
  /** The commits the session's steps made; null until every step has loaded. */
  commitCount: number | null;
  /** Opens the Tokens and cost tab, the spend's full view. */
  onShowCost: () => void;
}

type HeaderSummaryProps = Pick<
  SessionHeaderProps,
  "turnCosts" | "firstErrorId" | "onOpenStep" | "turnStarters" | "commitCount" | "onShowCost"
>;

interface SessionFactsProps extends HeaderSummaryProps {
  detail: SessionDetailOutput;
  nowMs: number;
  parentTitle: string | null;
}

interface FiguresProps extends HeaderSummaryProps {
  detail: SessionDetailOutput;
  nowMs: number;
}

/**
 * The session's header section: its state and title, its recorded figures and the tab bar.
 */
export function SessionHeader({
  sessionId,
  detail,
  parentTitle,
  tabs,
  tabActionsRef,
  ...summary
}: SessionHeaderProps) {
  return (
    // The page's first section: its title row, its facts and figures, then the tab bar on the seam
    // to the tab's own sections, so no line sits between the figures and the tabs.
    <section aria-label="Session" className="@container/session flex min-w-0 shrink-0 flex-col">
      <HeaderBody sessionId={sessionId} detail={detail} parentTitle={parentTitle} {...summary} />
      {/* The tab bar is the tabs' title row: a tab's glyphs start on the 20px content edge, its 8px
          hover box hanging outside it, and the open tab's controls end on the right one. As the
          section's last row it closes on the seam. */}
      <div className="section-head overflow-x-auto overflow-y-clip pl-3">
        {tabs}
        <div
          ref={tabActionsRef}
          className="ml-auto flex shrink-0 items-center gap-1 empty:hidden"
        />
      </div>
    </section>
  );
}

function HeaderBody({
  sessionId,
  detail,
  parentTitle,
  ...summary
}: Omit<SessionHeaderProps, "tabs" | "tabActionsRef">) {
  switch (detail.status) {
    case "pending":
      return (
        <output className="block">
          <span className="sr-only">Loading the session</span>
          <div aria-hidden="true" className="section-head">
            <Skeleton className="h-3 w-16" />
            <Skeleton className="h-4 w-80" />
          </div>
          <div aria-hidden="true" className={cn(FACTS_LINE, "h-0")}>
            <div className="flex h-full flex-wrap content-start gap-x-6 gap-y-1.5 overflow-clip">
              {FACT_SKELETONS.map((width, index) => (
                <span key={`fact-${String(index)}`} className="flex h-5 items-center gap-2">
                  <Skeleton className="h-3 w-12" />
                  <Skeleton className="h-3" width={width} />
                </span>
              ))}
            </div>
          </div>
          <CellGrid>
            {Array.from({ length: FIGURE_SKELETONS }, (_, index) => (
              <Cell key={`figure-${String(index)}`} label={<Skeleton className="h-3 w-14" />}>
                <dd className="flex h-6 items-center">
                  <Skeleton className="h-4 w-12" />
                </dd>
                {/* Tokens always draws its note and its waffle under its value. */}
                {index === 3 && (
                  <>
                    <dd className="mt-1.5 flex h-5 items-center">
                      <Skeleton className="h-3 w-20" />
                    </dd>
                    <dd className="max-sm:hidden">
                      <Skeleton className="h-1.5 w-full" />
                    </dd>
                  </>
                )}
              </Cell>
            ))}
          </CellGrid>
        </output>
      );
    case "error":
      // A failed refresh keeps the last good facts under its error.
      return (
        <>
          {detail.data === undefined && (
            <div className="section-head">
              <p className="truncate font-mono text-xs text-muted-foreground">{sessionId}</p>
            </div>
          )}
          <PanelError {...failedPanel(detail)} />
          {detail.data !== undefined && (
            <SessionFacts
              detail={detail.data.data}
              nowMs={detail.dataUpdatedAt}
              parentTitle={parentTitle}
              {...summary}
            />
          )}
        </>
      );
    case "success":
      return (
        <SessionFacts
          detail={detail.data.data}
          nowMs={detail.dataUpdatedAt}
          parentTitle={parentTitle}
          {...summary}
        />
      );
    default: {
      const unknown: never = detail;
      throw new Error(`cannot show session query ${JSON.stringify(unknown)}`);
    }
  }
}

/** The loading header's fact value widths, one per fact a typical session has. */
const FACT_SKELETONS = [20, 16, 24, 24, 28, 8, 20, 10] as const;
/** The loading header's figures, as many as a loaded one has. */
const FIGURE_SKELETONS = 7;

/**
 * The figures' grid (web/DESIGN.md "Alignment"): seven columns, four below a 1280px window, where
 * seven readings no longer fit, and two on a phone, each as wide as its widest cell with the spare
 * width shared out, a hairline between columns and rows. Cells pad 16px; the grid sits 4px in and
 * hangs 1px left and up into a clip, so the first column's rule and the first row's hide and its
 * text starts on the 20px content edge.
 */
function CellGrid({ children }: { children: ReactNode }) {
  return (
    <div className="min-w-0 pl-1">
      <div className="overflow-clip">
        <dl className="-ml-px grid grid-cols-header-figures max-[1280px]:-mt-px max-[1280px]:grid-cols-4 max-sm:grid-cols-3 max-[1280px]:[&>:last-child]:col-span-2 max-sm:[&>:last-child]:col-span-3">
          {children}
        </dl>
      </div>
    </div>
  );
}

// A fact occupies 20px plus a 6px row gap. Reserve the same rows while the header loads
// and while the timeline fills in the commit count. Extra facts can still wrap.
const FACTS_LINE =
  "flex min-h-43.75 flex-wrap content-start gap-x-6 gap-y-1.5 border-b border-line px-5 py-3 @[22rem]/session:min-h-37.25 @md/session:min-h-30.75 @xl/session:min-h-24.25 @2xl/session:min-h-17.75 @6xl/session:min-h-11.25";

/** A fact's value line. */
const FACT_VALUE = "flex h-5 min-w-0 items-center gap-1.5 text-xs whitespace-nowrap";

/**
 * One figure's cell: its label on the cell's top line and its value under it, so a row's labels
 * share a top and its values a baseline.
 */
function Cell({ label, children }: { label: ReactNode; children: ReactNode }) {
  return (
    <div
      className={cn(
        // Narrower, the grid wraps to four or two columns and rules every row alike; a figure's
        // column stays as wide as its reading.
        "flex flex-col border-l border-line px-4 py-3 max-[1280px]:border-t max-sm:py-2",
        // When the tiles wrap, the cost spark sits in a row of its own.
        "max-[1280px]:nth-6:min-h-20.75 max-sm:nth-6:min-h-0",
      )}
    >
      {/* On a phone, a label with both its buttons fills the last column to the screen's edge. */}
      <dt className="flex h-5 items-center gap-0.5 text-xs whitespace-nowrap text-muted-foreground max-sm:gap-0">
        {label}
      </dt>
      {children}
    </div>
  );
}

/** The loaded session's title, facts and summary of the measurements its source provides. */
function SessionFacts({ detail, nowMs, parentTitle, ...summary }: SessionFactsProps) {
  const { session, tree } = detail;
  const isRunning = sessionState(session, nowMs).level === "running";
  return (
    <>
      <TitleRow detail={detail} nowMs={nowMs} />
      <Facts detail={detail} parentTitle={parentTitle} commitCount={summary.commitCount} />
      {hasOnlyRunTree(session, tree) ? (
        <div className="flex flex-wrap items-center gap-x-5 gap-y-1 px-5 py-3 text-xs">
          <span className="tabular-nums">
            {countOf(session.turn_count, "turn")} · Duration{" "}
            {treeDurationText(tree.duration_ms, { end: session.end, isRunning })}
          </span>
          <span className="text-muted-foreground">
            Session time includes gaps between turns. The Grok Build SDK records runs, not
            individual calls or costs.
          </span>
          <Button size="sm" onClick={summary.onShowCost}>
            View tokens by turn
          </Button>
        </div>
      ) : (
        <CellGrid>
          <Figures detail={detail} nowMs={nowMs} {...summary} />
        </CellGrid>
      )}
    </>
  );
}

/** How a child session relates to its parent, as the header's parent fact names it. */
const RELATION_LABELS = {
  subagent: "Subagent of",
  fork: "Forked from",
  resume: "Resumed from",
  delegate: "Delegated by",
} as const;

function TitleRow({ detail, nowMs }: { detail: SessionDetailOutput; nowMs: number }) {
  const { session } = detail;
  const state = sessionState(session, nowMs);
  const { replay } = session;
  return (
    <div className="section-head min-w-0">
      <span className="shrink-0 text-xs/5">
        <SessionStatus state={state} />
      </span>
      <TruncatedText render={<p />} className="flex-1 text-base font-medium">
        <SessionName isPrompt={session.first_prompt !== null}>{sessionName(session)}</SessionName>
      </TruncatedText>
      {session.relation === "subagent" && (
        <Badge className="shrink-0">
          <BotIcon aria-hidden="true" className="size-3" />
          Subagent
        </Badge>
      )}
      {session.is_background && <Badge className="mt-0.5 shrink-0">background</Badge>}
      {replay !== null && (
        <Tooltip>
          <TooltipTrigger render={<Badge className="mt-0.5 shrink-0" />}>
            {replay.state === "replaying" ? "Replaying" : "Replay pending"},{" "}
            {replayProgress(replay.run)}
          </TooltipTrigger>
          <TooltipContent>
            <CardNote>
              Its figures can change until its replay step is done; {replayProgress(replay.run)}.
            </CardNote>
          </TooltipContent>
        </Tooltip>
      )}
    </div>
  );
}

/**
 * A replay run's progress: "120 of 1,904 steps", with "paused for disk" while the runner waits for
 * ClickHouse's disk and "stalled" when it stopped advancing otherwise.
 */
function replayProgress(run: NonNullable<SessionDetailOutput["session"]["replay"]>["run"]): string {
  const total = run.steps_total === null ? `${NO_VALUE} steps` : countOf(run.steps_total, "step");
  return `${formatValue(run.steps_done, "count")} of ${total}${stallText(run.stall)}`;
}

/** What holds a replay run, after its progress: none while it advances. */
function stallText(stall: ReplayStallOutput | null): string {
  if (stall === null) return "";
  switch (stall.kind) {
    case "low_disk":
      return ", paused for disk";
    case "failing":
    case "waiting":
      return ", stalled";
    default: {
      const unknown: never = stall.kind;
      throw new Error(`cannot read replay stall ${JSON.stringify(unknown)}`);
    }
  }
}

interface Fact {
  /** What the value is, muted before it on the facts' line. */
  readonly label: string;
  readonly value: ReactNode;
  /** The whole value on hover, where the line cuts it short or leaves a detail out. */
  readonly title?: string;
}

/**
 * The session's facts as one line of muted labels and their values, wrapping on a narrow screen,
 * each value capped in width and cut short past it. A fact with no value is left out.
 */
function Facts({
  detail,
  parentTitle,
  commitCount,
}: {
  detail: SessionDetailOutput;
  parentTitle: string | null;
  commitCount: number | null;
}) {
  const { session } = detail;
  const { orchestrator, parent_session_id: parentId } = session;
  const isParentPrompt =
    session.relation === "fork"
      ? detail.fork_parent?.first_prompt != null
      : detail.root_tree?.nodes.some(
          ({ session: { id, first_prompt: prompt } }) => id === parentId && prompt !== null,
        ) === true;
  const harnessVersion = [harnessName(session.harness), session.harness_version]
    .filter((part) => part !== null)
    .join(" ");
  // A Codex commit shows on the branch's hover, or in its place where no branch is known.
  const commit = session.codex_git_commit?.slice(0, 10) ?? null;
  // An install ran its calls on no login, so it shows as its billing and the host its agent
  // named, never as its raw id.
  const apiKeyLabel =
    session.install_host_names.length > 0
      ? `API key on ${session.install_host_names.join(", ")}`
      : "API key";
  const accountNames = [
    ...(session.account_emails.length > 0 ? session.account_emails : session.accounts),
    ...(session.installs.length > 0 ? [apiKeyLabel] : []),
  ].join(", ");
  const branch = session.git_branch ?? orchestrator?.git_branch ?? commit;
  // The server's canonical Project (`host/owner/repo`) as `owner/repo`; a remote it doesn't
  // support has none, and the session reads as its working folder, the remote in the tooltip.
  const repository = session.project?.split("/").slice(1).join("/") ?? null;
  const project = repository ?? (session.cwd === null ? null : folderName(session.cwd));
  const frameCount = session.artifacts.filter((artifact) => artifact.kind === "frame").length;
  const pullRequestCount = session.artifacts.filter(
    (artifact) => artifact.kind === "pull_request",
  ).length;
  const theme = useChartTheme();
  const modelSwatch: SwatchStyle = {
    "--fill": seriesColor("model", session.models[0] ?? "", 0, theme),
  };
  const facts: Array<Fact | null> = [
    parentId === null
      ? null
      : {
          label: "Parent",
          title: parentTitle ?? parentId,
          value: (
            <>
              {session.relation !== null && (
                <span className="shrink-0 text-muted-foreground">
                  {RELATION_LABELS[session.relation]}
                </span>
              )}
              {session.relation === "fork" && detail.fork_parent === null ? (
                parentId.slice(0, 12)
              ) : (
                <Link
                  to="/sessions/$sessionId"
                  params={{ sessionId: parentId }}
                  className="inline-flex min-w-0 items-center gap-1 hover:underline"
                >
                  <CornerLeftUpIcon
                    aria-hidden="true"
                    className="size-3.25 shrink-0 text-muted-foreground"
                  />
                  <span className="max-w-56 truncate">
                    <SessionName isPrompt={isParentPrompt}>
                      {parentTitle ?? parentId.slice(0, 12)}
                    </SessionName>
                  </span>
                </Link>
              )}
            </>
          ),
        },
    {
      label: "Harness",
      title:
        session.entrypoint === null
          ? harnessVersion
          : `${harnessVersion}, from ${surfaceName(session.entrypoint)}`,
      value: (
        <>
          {isHarness(session.harness) ? (
            <HarnessBadge harness={session.harness} />
          ) : (
            session.harness
          )}
          {session.harness_version !== null && (
            <span className="text-muted-foreground tabular-nums">{session.harness_version}</span>
          )}
        </>
      ),
    },
    session.models.length === 0
      ? null
      : {
          label: session.models.length === 1 ? "Model" : "Models",
          value: (
            <>
              <i aria-hidden="true" className="size-2 shrink-0 bg-(--fill)" style={modelSwatch} />
              {/* The "+N" button overhangs the line rather than heighten it. */}
              <span className="-my-0.5 flex items-center">
                <ModelList models={session.models} />
              </span>
            </>
          ),
        },
    accountNames === ""
      ? null
      : {
          label: "Account",
          title: accountNames,
          value: <span className="max-w-40 truncate">{accountNames}</span>,
        },
    project === null
      ? null
      : {
          label: repository === null ? "Working folder" : "Repository",
          title: [session.project, session.git_repository_url, session.cwd]
            .filter((part) => part !== null)
            .join("\n"),
          value: <span className="max-w-48 truncate">{project}</span>,
        },
    branch === null
      ? null
      : {
          label: "Branch",
          value: (
            <TruncatedPath
              path={branch}
              tip={commit === null || commit === branch ? branch : `${branch} at ${commit}`}
              className="max-w-56"
            />
          ),
        },
    // The timeline can arrive after the session. Keep Started and the other facts in place.
    {
      label: "Commits",
      title:
        commitCount === null
          ? "The commit count needs the complete timeline."
          : "Commits this session's shell calls made; their lines changed are not recorded",
      value: (
        <span
          className={cn(
            "min-w-9 tabular-nums",
            (commitCount === null || commitCount === 0) && "text-muted-foreground",
          )}
        >
          {commitCount === null ? NO_VALUE : formatCommitCount(commitCount)}
        </span>
      ),
    },
    pullRequestCount > 0
      ? {
          label: pullRequestCount === 1 ? "Pull request" : "Pull requests",
          value: <PullRequestLinks artifacts={session.artifacts} variant="header" />,
        }
      : null,
    frameCount === 0
      ? null
      : {
          label: "Artifacts",
          title: countOf(frameCount, "frame"),
          value: (
            <>
              <LayersIcon aria-hidden="true" className="size-3.25 shrink-0 text-muted-foreground" />
              {formatValue(frameCount, "count")} published
            </>
          ),
        },
    orchestrator === null
      ? null
      : {
          label: orchestrator.id === "t3code" ? "T3 Code thread" : `${orchestrator.id} thread`,
          title: [orchestrator.thread_title, orchestrator.worktree]
            .filter((part) => part !== null)
            .join("\n"),
          value: <span className="max-w-40 truncate">{orchestrator.thread_title ?? NO_VALUE}</span>,
        },
    {
      label: "Started",
      value: (
        <span>
          <Moment iso={session.start}>
            {momentText(Date.parse(session.start), Date.parse(session.start))}
          </Moment>
        </span>
      ),
    },
    session.root_session_id === session.id || session.root_session_id === parentId
      ? null
      : {
          label: "Root session",
          value: (
            <Link
              to="/sessions/$sessionId"
              params={{ sessionId: session.root_session_id }}
              className="font-mono hover:underline"
            >
              {session.root_session_id.slice(0, 12)}
            </Link>
          ),
        },
  ];
  return (
    <dl className={FACTS_LINE}>
      {facts
        .filter((fact) => fact !== null)
        .map((fact) => (
          <div key={fact.label} className="flex min-w-0 items-center gap-2">
            <dt className="text-xs whitespace-nowrap text-muted-foreground">{fact.label}</dt>
            {fact.title === undefined ? (
              <dd className={FACT_VALUE}>{fact.value}</dd>
            ) : (
              // What the fact cuts short, whole in the shared tooltip.
              <Tooltip>
                <TooltipTrigger render={<dd className={FACT_VALUE} />}>{fact.value}</TooltipTrigger>
                <TooltipContent>{fact.title}</TooltipContent>
              </Tooltip>
            )}
          </div>
        ))}
    </dl>
  );
}

function formatCommitCount(count: number): string {
  return count === 0 ? "none" : formatValue(count, "count");
}

/** One headline figure: its label, its value, and the line under it. */
interface Figure {
  readonly label: string;
  /** The formatted value, its unit set smaller where it follows the digits. */
  readonly value: string;
  /** What the value is out of, smaller after it, such as " of 200.0K". */
  readonly of?: string;
  /** Errors color their count: critical with any, faint with none. */
  readonly tone?: "critical" | "none";
  /** A warning under the value, such as spend of unknown billing; everything else goes in `info`. */
  readonly note?: ReactNode;
  /** An `InfoTip` at the label row's end, with what the figure counts. */
  readonly info?: ReactNode;
  /** The caveats that hold now, as a `WarningTip` after the info (web/DESIGN.md "States"). */
  readonly warnings?: readonly string[];
  /** Opens the list of what the figure leaves out, beside its warning. */
  readonly onShowMissing?: () => void;
  readonly chart?: ReactNode;
  readonly onOpen?: () => void;
}

/** The session's call-based figures, led by its time span; `nowMs` is when they were fetched. */
function Figures({
  detail,
  nowMs,
  turnCosts,
  firstErrorId,
  onOpenStep,
  turnStarters,
  onShowCost,
}: FiguresProps) {
  const { session, tree } = detail;
  const spanContext = { isRunning: sessionState(session, nowMs).level === "running", nowMs };
  const input = inputTokens(session.tokens);
  const kindTokens = tokenKinds(session.tokens);
  const largestNote = largestKindNote(kindTokens);
  const personTurnCount = session.turn_count - session.harness_turn_count;
  const basis = useSpendBasis();
  const amounts = dollarAmounts(tree.cost_estimated_nano_usd);
  const costNotes = spendReading(
    tree.cost_estimated_nano_usd,
    tree.unpriced_line_count,
    basis,
  ).notes;
  const params = sessionUncountedParams(session.id);
  const uncountedQuery = useUncounted(params);
  const [isUncountedOpen, setIsUncountedOpen] = useState(false);
  const uncounted = uncountedQuery.data?.data;
  // Tokens and model calls are the session's own, and its cost its whole tree's.
  const ownUncountedLine = uncountedLine(uncounted?.own_reply_count ?? 0, 0);
  const ownMissing =
    ownUncountedLine === null
      ? {}
      : { warnings: [ownUncountedLine], onShowMissing: () => setIsUncountedOpen(true) };
  const treeUncountedLine = uncountedLine(uncounted?.reply_count ?? 0, 0, uncounted?.record_count);
  const costWarnings = [...costNotes, ...(treeUncountedLine === null ? [] : [treeUncountedLine])];
  const figures: Figure[] = [
    {
      label: "Duration",
      value: spanDurationText(session, spanContext),
      info: (
        <InfoTip label="About duration">
          <DurationInfo detail={detail} nowMs={nowMs} />
        </InfoTip>
      ),
    },
    {
      label: "Turns",
      value: formatValue(session.turn_count, "count"),
      info: (
        <InfoTip label="About turns">
          <p>
            {turnStarters === null
              ? `${countOf(personTurnCount, "turn")} not started by the harness; their starters have not all loaded.`
              : `${countOf(turnStarters.person, "prompt")} from you; ${countOf(turnStarters.unknown, "turn")} with no starter recorded.`}{" "}
            {countOf(session.harness_turn_count, "turn")} the harness started.
          </p>
        </InfoTip>
      ),
    },
    {
      label: "Model calls",
      value: formatValue(session.llm_call_count, "count"),
      ...ownMissing,
      info: (
        <InfoTip label="About model calls">
          <p>{countOf(session.tool_call_count, "tool call")}.</p>
          <p>
            {tree.child_session_count > 0
              ? `The session's own model and tool calls; its ${countOf(tree.child_session_count, "child session")} count their own.`
              : "The session's own model and tool calls."}
          </p>
        </InfoTip>
      ),
    },
    {
      label: "Tokens",
      value: formatValue(tokenTotal(session.tokens), "count"),
      ...ownMissing,
      info: (
        <InfoTip label="About tokens">
          <TokenInfo tokens={session.tokens} input={input} />
        </InfoTip>
      ),
      // The waffle's largest kind, readable at rest; its card reads every kind.
      ...(largestNote === null ? {} : { note: largestNote }),
      chart: (
        <dd className="w-0 min-w-full max-sm:hidden">
          <TokenMix tokens={kindTokens} fill />
        </dd>
      ),
    },
    {
      label: "Context peak",
      value:
        session.context_peak_tokens === null
          ? NO_VALUE
          : formatValue(session.context_peak_tokens, "count"),
      ...(session.context_window_tokens === null
        ? {}
        : { of: ` of ${formatValue(session.context_window_tokens, "count")}` }),
      info: (
        <InfoTip label="About context peak">
          <p>The most context one model call filled.</p>
          <p>{countOf(session.compaction_count, "compaction")}.</p>
        </InfoTip>
      ),
    },
    {
      // The tree's money toward the top bar's basis; billing unknown outside the basis shows in
      // its note.
      label: SPEND_BASIS_NAMES[basis],
      // A tree whose every call is unpriced reads a dash, as its spend does in the list, and so
      // does one whose every cost is of unknown billing outside the basis: $0.00 would say it
      // cost nothing.
      value:
        isUnpriced(amounts, tree.unpriced_line_count) ||
        (basisAmount(amounts, basis) === 0 && amounts.unknown > 0)
          ? NO_VALUE
          : spendText(amounts, basis),
      ...(amounts.unknown === 0 || isBasisKind("unknown", basis)
        ? {}
        : {
            note: `${moneyText("unknown", amounts.unknown)} ${BILLING_NAMES.unknown.toLowerCase()}`,
          }),
      // A session that spent nothing per turn draws no spark: a flat baseline says nothing.
      ...(turnCosts === null ||
      turnCosts.length < 2 ||
      turnCosts.every((cost) => cost === null || cost === 0)
        ? {}
        : {
            // One thin bar per turn under the figure, the session's spend as it went, in the chart
            // accent; a click opens it at a readable size (web/DESIGN.md "Charts").
            chart: (
              // Zero wide to the grid's sizing, so the spark takes its column's width and never sets it.
              // Flush to the tile's bottom border and edge to edge across it, under its 16px
              // sides and 12px foot (web/DESIGN.md "Charts").
              <dd className="-mx-4 mt-auto -mb-3 w-0 min-w-tile-bleed pt-1.5 max-sm:hidden">
                <TurnSpendPopover turnCosts={turnCosts} onShowCost={onShowCost} />
              </dd>
            ),
          }),
      // Unpriced lines, billing with no evidence and replies no total counts, as its caveats.
      ...(costWarnings.length === 0 ? {} : { warnings: costWarnings }),
      ...(treeUncountedLine === null ? {} : { onShowMissing: () => setIsUncountedOpen(true) }),
      info: (
        <InfoTip label="About cost">
          <CostInfo detail={detail} hasTurnCosts={turnCosts !== null && turnCosts.length >= 2} />
        </InfoTip>
      ),
    },
    {
      // Failed model requests and their attempts; the timeline's "Failed" filter counts steps instead.
      label: "Request errors",
      value: formatValue(session.error_count, "count"),
      tone: session.error_count > 0 ? "critical" : "none",
      ...(firstErrorId === null || session.error_count === 0
        ? {}
        : { onOpen: () => onOpenStep(firstErrorId) }),
      info: (
        <InfoTip label="About request errors">
          <p>Model requests that failed, with their failed attempts.</p>
          <p>{countOf(session.failed_tool_call_count, "failed tool call")}.</p>
          <p>{formatValue(session.retryable_error_count, "count")} of them retryable.</p>
          <p>{countOf(session.denied_tool_call_count, "tool call")} denied.</p>
          <p>
            The timeline's Failed filter counts every step that ended in an error: tool calls, model
            calls and turns.
          </p>
        </InfoTip>
      ),
    },
  ];
  const cells = figures.map((figure) => (
    <Cell
      key={figure.label}
      label={
        <>
          {figure.label}
          {/* The 24px button overhangs the label's line rather than heighten it. */}
          {figure.info !== undefined && <span className="-my-1">{figure.info}</span>}
          {figure.warnings !== undefined && (
            <span className="-my-1">
              <WarningTip
                message={figure.warnings}
                action={
                  figure.onShowMissing !== undefined && (
                    <PopoverClose
                      render={<Button size="xs">Show list</Button>}
                      onClick={figure.onShowMissing}
                    />
                  )
                }
              />
            </span>
          )}
        </>
      }
    >
      <dd
        className={cn(
          "text-lg/6 font-medium whitespace-nowrap tabular-nums",
          figure.tone === "critical" && "text-critical",
          figure.tone === "none" && "text-fg-3",
        )}
      >
        {figure.onOpen === undefined ? (
          <>
            {figure.value}
            {figure.of !== undefined && (
              <span className="ml-1 text-sm font-normal text-muted-foreground max-sm:hidden">
                {figure.of}
              </span>
            )}
          </>
        ) : (
          <Tooltip>
            <TooltipTrigger
              render={
                <button
                  type="button"
                  aria-label={`Go to the first error, ${countOf(session.error_count, "request error")}`}
                  className="relative min-w-6 pressable rounded-sm text-left underline decoration-critical/40 underline-offset-4 after:absolute after:inset-0 hover:decoration-critical focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:after:-inset-2.5"
                  onClick={figure.onOpen}
                />
              }
            >
              {figure.value}
            </TooltipTrigger>
            <TooltipContent>Go to the first error</TooltipContent>
          </Tooltip>
        )}
      </dd>
      {figure.note !== undefined && (
        <dd className="mt-1.5 truncate text-xs/5 text-muted-foreground">{figure.note}</dd>
      )}
      {figure.chart}
    </Cell>
  ));
  return (
    <>
      {cells}
      {isUncountedOpen && uncounted !== undefined && (
        <UncountedSheet
          params={params}
          list={uncounted}
          onClose={() => setIsUncountedOpen(false)}
        />
      )}
    </>
  );
}

/**
 * The cost figure's sparkline, one bar per turn toward the top bar's basis, which opens on click
 * the same spend as a chart with axes and exact values on hover, and a way to the Tokens and cost
 * tab.
 */
function TurnSpendPopover({
  turnCosts,
  onShowCost,
}: {
  turnCosts: ReadonlyArray<number | null>;
  onShowCost: () => void;
}) {
  const basis = useSpendBasis();
  const label = `${SPEND_BASIS_NAMES[basis]} by turn`;
  const [isOpen, setIsOpen] = useState(false);
  return (
    <Popover modal open={isOpen} onOpenChange={setIsOpen}>
      <PopoverTrigger
        aria-label={`${label}, own model calls`}
        variant="spark"
        className="block w-full"
      >
        {/* Each bar reads its own turn and spend on hover. */}
        <Spark
          series={[{ id: "cost", values: turnCosts }]}
          colorBy="accent"
          shape="bars"
          isFlush
          className="h-5 w-full"
          labels={turnCosts.map(
            (cost, index) =>
              `Turn ${String(index + 1)} · ${cost === null ? "no price" : moneyText(basis, cost)}`,
          )}
        />
      </PopoverTrigger>
      <PopoverContent align="start" variant="flush" className="w-120">
        <div className="section-head">
          <h3 className="section-title">{label}</h3>
          <span className="text-xs text-muted-foreground">own model calls</span>
          <button
            type="button"
            className="ml-auto text-xs text-primary hover:underline"
            onClick={() => {
              setIsOpen(false);
              onShowCost();
            }}
          >
            View in Tokens and cost
          </button>
        </div>
        <div className="px-5 py-(--section-head-gap)">
          <CategoryBarsChart
            state={{
              status: "success",
              data: {
                categories: turnCosts.map((_, index) => `Turn ${String(index + 1)}`),
                series: [{ id: "cost", name: SPEND_BASIS_NAMES[basis], values: turnCosts }],
                totalSplit: null,
              },
            }}
            label={label}
            emptyMessage={SPEND_BASIS_EMPTY_PHRASES[basis]}
            unit="usd"
            moneyKind={basis}
            colorBy="accent"
            legend="none"
            yTitle={`USD ${SPEND_BASIS_PHRASES[basis]}`}
          />
        </div>
      </PopoverContent>
    </Popover>
  );
}

/** The tokens figure's info: the four kinds its bar shows, and the share of input read from cache. */
function TokenInfo({ tokens, input }: { tokens: TokenCountsOutput; input: number }) {
  const kinds = [
    ["Input, uncached", tokens.input_uncached],
    ["Cache read", tokens.cache_read],
    ["Cache write", tokens.cache_write_5m + tokens.cache_write_1h + tokens.cache_write_unspecified],
    ["Output", tokens.output],
  ] as const;
  return (
    <>
      {kinds.map(([kind, count]) => (
        <CardRow key={kind} name={kind}>
          {formatValue(count, "count")}
        </CardRow>
      ))}
      <CardNote>
        {input === 0
          ? "No input tokens."
          : `${formatShare(tokens.cache_read / input)} of input read from cache.`}{" "}
        The bar shows the four kinds in that order. Tokens from unlisted calls count here without
        increasing Model calls.
      </CardNote>
    </>
  );
}

/**
 * The duration figure's info: what it counts, the time it waited on the user, its tree's duration,
 * its last activity where that isn't its end, and how it ended.
 */
function DurationInfo({ detail, nowMs }: { detail: SessionDetailOutput; nowMs: number }) {
  const { session, tree } = detail;
  const isRunning = sessionState(session, nowMs).level === "running";
  const lastActivity = session.last_activity_at;
  const isActiveAfterEnd =
    lastActivity !== null &&
    (session.end === null || Date.parse(lastActivity) > Date.parse(session.end));
  return (
    <>
      <p>
        From the session&apos;s start to its end, or to its last activity where that comes later;
        child sessions aside.
      </p>
      <p>
        Started: <Moment iso={session.start}>{momentText(Date.parse(session.start), nowMs)}</Moment>
      </p>
      <p>
        Ended:{" "}
        {session.end === null ? (
          spanEndText(session, { isRunning, nowMs })
        ) : (
          <Moment iso={session.end}>{momentText(Date.parse(session.end), nowMs)}</Moment>
        )}
      </p>
      <p>
        {session.wait_ms > 0 ? (
          <>
            <span>{formatDuration(session.wait_ms)}</span> waiting on you
          </>
        ) : (
          "No waits on you"
        )}
      </p>
      {tree.child_session_count > 0 && (
        <p>
          With its {countOf(tree.child_session_count, "child session")}:{" "}
          <span>{treeDurationText(tree.duration_ms, { end: session.end, isRunning })}</span>
        </p>
      )}
      {isActiveAfterEnd && (
        <p>
          Last activity:{" "}
          <span>
            <Moment iso={lastActivity}>{momentText(Date.parse(lastActivity), nowMs)}</Moment>
          </span>
        </p>
      )}
      {session.end_reason !== null && <p>End reason: {session.end_reason}</p>}
    </>
  );
}

/** What the cost tip says the two figures are. */
const COST_DEFINITION =
  "Estimate is scry's price for all tokens at API list prices, including those from unlisted calls. " +
  "Reported is what the " +
  "harness sent (Claude Code per call, Codex per turn). Where both cover a call they agree to the " +
  "cent; a call with no report has an estimate only, and the estimate leaves out server-tool fees " +
  "such as web search.";

/**
 * The cost figure's info: the estimate and the reported cost at each scope,
 * the tree's split by billing kind, what the two figures are, why any billing is unknown and the
 * call lines no price covers, and how the session was billed.
 */
function CostInfo({
  detail,
  hasTurnCosts,
}: {
  detail: SessionDetailOutput;
  hasTurnCosts: boolean;
}) {
  const { tree, billing } = detail;
  const amounts = dollarAmounts(tree.cost_estimated_nano_usd);
  const billingLine = billing === null ? null : billingText(billing);
  return (
    <>
      <CostScopeTable detail={detail} />
      {!isUnpriced(amounts, tree.unpriced_line_count) && (
        <MoneySplit name="Estimate" amounts={amounts} previous={null} />
      )}
      <CardNote>{COST_DEFINITION}</CardNote>
      {hasTurnCosts && (
        <CardNote>
          The bars show this session’s spend by turn. The headline also includes child sessions and
          costs without a turn.
        </CardNote>
      )}
      {billingLine !== null && <CardNote>{billingLine}</CardNote>}
    </>
  );
}

/**
 * One scope's two costs, in dollars: its estimate per billing kind, null where no call in it had a
 * price, and its reported cost, null where no session in it reported one.
 */
interface ScopeCost {
  readonly scope: string;
  readonly estimate: BillingAmounts | null;
  readonly reported: number | null;
}

/**
 * The session's estimate beside its reported cost, then its child sessions' and the tree's where
 * it has any, so each figure sits beside one of its own scope.
 */
function CostScopeTable({ detail }: { detail: SessionDetailOutput }) {
  const basis = useSpendBasis();
  const { session, tree } = detail;
  const ownEstimate = dollarAmounts(session.cost_estimated_nano_usd);
  const totalEstimate = dollarAmounts(tree.cost_estimated_nano_usd);
  const childEstimate: BillingAmounts = {
    metered: totalEstimate.metered - ownEstimate.metered,
    overflow: totalEstimate.overflow - ownEstimate.overflow,
    included: totalEstimate.included - ownEstimate.included,
    unknown: totalEstimate.unknown - ownEstimate.unknown,
  };
  const priced = (estimate: BillingAmounts, unpricedLineCount: number) =>
    isUnpriced(estimate, unpricedLineCount) ? null : estimate;
  const dollars = (nano: number | null) => (nano === null ? null : nano / NANO_USD_PER_USD);
  // Child sessions none of which reported read a dash, not $0.00.
  const ownReportedCount = session.cost_reported_nano_usd === null ? 0 : 1;
  const own: ScopeCost = {
    scope: "This session",
    estimate: priced(ownEstimate, session.unpriced_line_count),
    reported: dollars(session.cost_reported_nano_usd),
  };
  const childSessions: ScopeCost = {
    scope: countOf(tree.child_session_count, "child session"),
    estimate: priced(childEstimate, tree.unpriced_line_count - session.unpriced_line_count),
    reported:
      tree.cost_reported === null || tree.cost_reported.session_count === ownReportedCount
        ? null
        : dollars(tree.cost_reported.nano_usd - (session.cost_reported_nano_usd ?? 0)),
  };
  const total: ScopeCost = {
    scope: "Whole tree",
    estimate: priced(totalEstimate, tree.unpriced_line_count),
    reported: dollars(tree.cost_reported?.nano_usd ?? null),
  };
  const hasChildSessions = tree.child_session_count > 0;
  // Each scope's estimate as its row's value, its reported cost under it.
  const row = ({ scope, estimate, reported }: ScopeCost) => (
    <CardRow
      key={scope}
      name={scope}
      detail={`Reported ${reported === null ? NO_VALUE : moneyText("spent", reported)}`}
    >
      {estimate === null ? NO_VALUE : spendText(estimate, basis)}
    </CardRow>
  );
  return (
    <div className="mb-1.5">
      <CardTitle>Estimate, beside the reported cost</CardTitle>
      {row(own)}
      {hasChildSessions && row(childSessions)}
      {hasChildSessions && <CardDivider>{row(total)}</CardDivider>}
    </div>
  );
}

/** How the session was billed, from its billing facet: "Signed in with Chatgpt (OpenAI)". */
function billingText(billing: NonNullable<SessionDetailOutput["billing"]>): string | null {
  const {
    auth_mode: authMode,
    provider,
    claude_code_fast_mode_state: fastMode,
    claude_code_fast_mode_disabled_reason: fastModeOffReason,
  } = billing;
  const byProvider = provider === null ? "" : ` (${provider})`;
  const offReason = fastModeOffReason === null ? "" : ` (${fastModeOffReason})`;
  const parts = [
    authMode === null ? provider : `Signed in with ${authMode}${byProvider}`,
    fastMode === null ? null : `Fast mode ${fastMode}${offReason}`,
  ].filter((part) => part !== null);
  return parts.length === 0 ? null : parts.join(". ");
}
