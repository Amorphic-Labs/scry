import {
  getGetSessionQueryOptions,
  getSessionMarkdownUrl,
  getTurnCostsQueryOptions,
} from "@scry/api/endpoints/sessions/sessions";
import { useInfiniteQuery, useQuery } from "@tanstack/react-query";
import type { RefetchOptions } from "@tanstack/react-query";
import { useHotkeys } from "@tanstack/react-hotkeys";
import type { Hotkey } from "@tanstack/react-hotkeys";
import { Link, getRouteApi } from "@tanstack/react-router";
import { cn } from "cn";
import ArrowDownIcon from "lucide-react/icons/arrow-down";
import ArrowUpIcon from "lucide-react/icons/arrow-up";
import ChartGanttIcon from "lucide-react/icons/chart-gantt";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import CoinsIcon from "lucide-react/icons/coins";
import CopyIcon from "lucide-react/icons/copy";
import { copyText } from "#/components/ui/copy-text";
import FlameIcon from "lucide-react/icons/flame";
import LinkIcon from "lucide-react/icons/link";
import DownloadIcon from "lucide-react/icons/download";
import ListTreeIcon from "lucide-react/icons/list-tree";
import MessagesSquareIcon from "lucide-react/icons/messages-square";
import RadioIcon from "lucide-react/icons/radio";
import TableIcon from "lucide-react/icons/table";
import { Activity, useDeferredValue, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { Button, buttonVariants } from "#/components/ui/button";
import { formatValue } from "#/components/charts/format";
import { Kbd } from "#/components/ui/kbd";
import { TruncatedText } from "#/components/ui/truncated-text";
import { TipButton } from "#/components/ui/tip-button";
import { HeaderActions, HeaderCrumbs } from "#/components/shell/header-slots";
import { Tabs, TabsList, TabsTrigger } from "#/components/ui/tabs";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { useAppearance } from "#/lib/appearance";
import { downloadFile } from "#/lib/download-file";
import { basisAmount, dollarAmounts, useSpendBasis } from "#/lib/billing";
import { ADJACENT_WINDOW, useAdjacentSessions } from "./adjacent-sessions";
import type { AdjacentSession, AdjacentSessions } from "./adjacent-sessions";
import { conversation, toolUses, turnPrompt } from "./conversation-entries";
import { RunTable } from "./run-table";
import { SessionConversation } from "./session-conversation";
import { SessionCost } from "./session-cost";
import { SessionHeader } from "./session-header";
import {
  HEADER_PARAMS,
  SESSION_TABS,
  messagesOptions,
  sessionTab,
  timelineOptions,
  useEveryPage,
  wholeTimelineSteps,
  rootTree,
} from "./session-queries";
import type { SessionTab } from "./session-queries";
import { SessionStatistics } from "./session-statistics";
import { SessionTail } from "./session-tail";
import { toolArguments } from "#/lib/tool-arguments";
import { isCommit, isRequestError, sessionRunningUntilMs, turnFacts } from "./session-steps";
import type { StepContext } from "./session-steps";
import { SessionTimeline } from "./session-timeline";
import type { TraceView } from "./session-timeline";
import { SessionTree } from "./session-tree";
import { LiveDot } from "#/components/live-dot";
import { givenName, sessionName } from "#/lib/session-name";
import { RUNNING_IDLE_MS, hasCallSummary } from "#/routes/sessions/-components/session-list";
import { openLiveFeed } from "#/lib/live-feed";
import { useSessionLive } from "./use-session-live";

const route = getRouteApi("/sessions/$sessionId/");

/**
 * How long a read of the session's page stays fresh, in milliseconds, so a completed hover
 * prefetch serves the page that opens; the live feed, not this, says when it changed.
 */
const SESSION_FRESH_MS = 30_000;

const TAB_LABELS = {
  timeline: { label: "Timeline", Icon: ChartGanttIcon },
  flame: { label: "Flame graph", Icon: FlameIcon },
  conversation: { label: "Conversation", Icon: MessagesSquareIcon },
  statistics: { label: "Statistics", Icon: TableIcon },
  cost: { label: "Tokens and cost", Icon: CoinsIcon },
  tail: { label: "Live tail", Icon: RadioIcon },
  tree: { label: "Tree", Icon: ListTreeIcon },
} as const satisfies Record<SessionTab, { label: string; Icon: typeof TableIcon }>;

/**
 * A tab whose content scrolls in its own box under the header. A phone's header leaves the box a few
 * rows, so there it takes the whole window and the page scrolls to it.
 */
const SCROLLED_PANE = "flex min-h-80 flex-1 flex-col max-sm:min-h-page-fill";

// The key that picks each tab, its place in the tab bar; the flame graph is the Timeline's other view.
const TAB_HOTKEYS = {
  conversation: "1",
  timeline: "2",
  flame: "7",
  tail: "3",
  statistics: "4",
  cost: "5",
  tree: "6",
} as const satisfies Record<SessionTab, Hotkey>;

// A session id shows its first 12 of 32 hex characters, as the session tree's rows do.
const SHORT_ID_LENGTH = 12;

/** Each list's arrows: what each is called, and what it says with no session at the list's end. */
const ADJACENT_LABELS = {
  roots: {
    above: { label: "Newer session", none: `No newer session within ${ADJACENT_WINDOW.label}` },
    below: { label: "Older session", none: `No older session within ${ADJACENT_WINDOW.label}` },
  },
  siblings: {
    above: { label: "Previous subagent", none: "No previous subagent" },
    below: { label: "Next subagent", none: "No next subagent" },
  },
} as const satisfies Record<
  AdjacentSessions["list"],
  Record<"above" | "below", { label: string; none: string }>
>;

/**
 * An arrow button to the session above or below this one in its list, with its key; disabled at
 * the list's end, where `none` says so, and until the list is read.
 */
function AdjacentLink({
  session,
  label,
  none,
  hotkey,
  children,
}: {
  session: AdjacentSession;
  label: string;
  none: string;
  hotkey: string;
  children: ReactNode;
}) {
  const { hasSingleKeyShortcuts } = useAppearance();
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          session.status === "found" ? (
            // A link styled as the kit's icon button, so it keeps a link's role.
            <Link
              to="/sessions/$sessionId"
              params={{ sessionId: session.sessionId }}
              // The next session opens on the tab the reader is on, to compare like with like.
              search={true}
              aria-label={label}
              aria-keyshortcuts={hasSingleKeyShortcuts ? hotkey : undefined}
              className={buttonVariants({ variant: "ghost", size: "icon" })}
            />
          ) : (
            <Button variant="ghost" size="icon" aria-label={label} disabled focusableWhenDisabled />
          )
        }
      >
        {children}
      </TooltipTrigger>
      <TooltipContent>
        {session.status === "none" ? none : label} {hasSingleKeyShortcuts && <Kbd>{hotkey}</Kbd>}
      </TooltipContent>
    </Tooltip>
  );
}

/**
 * Reads every page of the steps and messages again, through `refetches`, once each time a
 * refresh of the session's facts shows they were stored again (`settled_at`): a settle
 * stores the steps and the facts together, and follows a late record, a new batch or a replay.
 * `settledAt` is that of the facts the rest were read with: the facts fresh when the page
 * mounted, else the first read since, and undefined until then; it sets the baseline. A settle
 * seen while the tab is hidden reads again once it shows.
 */
function useRereadOnSettle(
  settledAt: string | undefined,
  refetches: ReadonlyArray<(options?: RefetchOptions) => Promise<unknown>>,
): void {
  const lastSettledAt = useRef(settledAt);
  const isRereadDue = useRef(false);
  useEffect(() => {
    const before = lastSettledAt.current;
    lastSettledAt.current = settledAt;
    if (before !== undefined && before !== settledAt) isRereadDue.current = true;
    const reread = () => {
      if (!isRereadDue.current || document.visibilityState === "hidden") return;
      isRereadDue.current = false;
      // A read already under way may predate the settle, so it starts again. A failed read shows
      // in its own tab.
      for (const refetch of refetches) void refetch({ cancelRefetch: true });
    };
    reread();
    document.addEventListener("visibilitychange", reread);
    return () => document.removeEventListener("visibilitychange", reread);
  }, [settledAt, refetches]);
}

/** The pane a tab shows in: the Timeline tab holds both the waterfall and the flame graph. */
function paneOf(tab: SessionTab): SessionTab {
  return tab === "flame" ? "timeline" : tab;
}

/** The tab each of the Timeline's views opens. */
const VIEW_TABS: Record<TraceView, SessionTab> = { waterfall: "timeline", flame: "flame" };

/** The Timeline's view a tab shows. */
function viewOf(tab: SessionTab): TraceView {
  return tab === "flame" ? "flame" : "waterfall";
}

/**
 * A tab's panel, drawn by the page rather than Base UI's `Tabs.Panel`, whose mount transition shows
 * the incoming panel from an empty box and so shifts the layout on every switch. A tab opened once
 * stays mounted while hidden, so coming back finds its folds, filters and selection as they were;
 * one never opened isn't drawn.
 */
function TabPane({
  value,
  current,
  visited,
  className,
  children,
}: {
  value: SessionTab;
  current: SessionTab;
  visited: ReadonlySet<SessionTab>;
  className?: string;
  children: ReactNode;
}) {
  if (!visited.has(value)) return null;
  return (
    <Activity mode={value === paneOf(current) ? "visible" : "hidden"}>
      <div
        role="tabpanel"
        id={tabPanelId(value)}
        aria-labelledby={tabId(value)}
        data-slot="tabs-content"
        className={cn("flex-1 text-sm outline-none", className)}
      >
        {children}
      </div>
    </Activity>
  );
}

/** The id of a tab in the tab bar, which names its panel. */
function tabId(tab: SessionTab): string {
  return `session-tab-${tab}`;
}

/** The id of a tab's panel, which its tab controls. */
function tabPanelId(tab: SessionTab): string {
  return `session-tab-panel-${tab}`;
}

/** The scroll boxes in the open tab's panel, in document order: those marked `data-tab-scroll`. */
function tabScrollBoxes(root: HTMLElement | null): HTMLElement[] {
  return [
    ...(root?.querySelectorAll<HTMLElement>("[data-slot=tabs-content] [data-tab-scroll]") ?? []),
  ].filter((box) => box.scrollHeight > box.clientHeight);
}

/**
 * Keeps each tab's scroll, the window's and its own boxes', while the page is open: `remember`
 * records the open tab's before a switch, and the tab switched to comes back where it was left,
 * once its content is tall enough to hold that place (a few frames at most).
 */
function useTabScroll(tab: SessionTab) {
  const rootRef = useRef<HTMLDivElement>(null);
  const kept = useRef(new Map<SessionTab, readonly number[]>());
  useLayoutEffect(() => {
    const saved = kept.current.get(tab);
    if (saved === undefined) return undefined;
    let frame = 0;
    let tries = 0;
    const restore = () => {
      const [windowTop = 0, ...tops] = saved;
      globalThis.scrollTo({ top: windowTop, behavior: "instant" });
      const boxes = tabScrollBoxes(rootRef.current);
      for (const [index, box] of boxes.entries()) box.scrollTop = tops[index] ?? 0;
      const isPlaced =
        Math.abs(globalThis.scrollY - windowTop) < 2 &&
        boxes.length >= tops.length &&
        boxes.every((box, index) => Math.abs(box.scrollTop - (tops[index] ?? 0)) < 2);
      tries += 1;
      if (!isPlaced && tries < 30) frame = requestAnimationFrame(restore);
    };
    restore();
    return () => cancelAnimationFrame(frame);
  }, [tab]);
  const remember = () => {
    kept.current.set(tab, [
      globalThis.scrollY,
      ...tabScrollBoxes(rootRef.current).map((box) => box.scrollTop),
    ]);
  };
  return { rootRef, remember };
}

/**
 * When a session last active at `lastActivityAt` stops running by the list's rule, in epoch
 * milliseconds, once that instant has passed, and null before: the page reads the facts again
 * only when they change, and no change follows a session's last settle, so this instant ends its
 * running.
 */
function useIdleAtMs(lastActivityAt: string | null): number | null {
  const [idleAtMs, setIdleAtMs] = useState<number | null>(null);
  useEffect(() => {
    if (lastActivityAt === null) return undefined;
    const endMs = Date.parse(lastActivityAt) + RUNNING_IDLE_MS;
    // Only a render: the running state is computed from the facts already read.
    const timer = setTimeout(() => setIdleAtMs(endMs), Math.max(0, endMs - Date.now()));
    return () => clearTimeout(timer);
  }, [lastActivityAt]);
  return idleAtMs;
}

/**
 * One session's page: its header facts and figures over six tabs: its timeline, its conversation,
 * its statistics, its tokens and cost, its live tail and its tree. A child session opens this same
 * page.
 */
export function SessionPage({ sessionId }: { sessionId: string }) {
  const search = route.useSearch();
  const navigate = route.useNavigate();
  const tab = sessionTab(search);
  const basis = useSpendBasis();
  // The live feed says when each part of the page changed (`useSessionLive`). The facts, which
  // hold the tree, also read again on every focus, and each settle re-reads the rest.
  const detail = useQuery({
    ...getGetSessionQueryOptions(sessionId, HEADER_PARAMS),
    staleTime: SESSION_FRESH_MS,
    refetchOnWindowFocus: "always",
  });
  const session = detail.data?.data.session;
  const idleAtMs = useIdleAtMs(session?.last_activity_at ?? null);
  const runningUntilMs = sessionRunningUntilMs(
    session,
    idleAtMs === null ? detail.dataUpdatedAt : Math.max(detail.dataUpdatedAt, idleAtMs),
  );
  // The steps and messages read again only when the live feed or the facts' settle says so; each
  // list shows its first page as soon as it arrives and reads the rest behind it.
  const stepsRefresh = { staleTime: SESSION_FRESH_MS, refetchOnWindowFocus: false } as const;
  const timeline = useInfiniteQuery({ ...timelineOptions(sessionId, search), ...stepsRefresh });
  const messages = useInfiniteQuery({ ...messagesOptions(sessionId, search), ...stepsRefresh });
  // A recorded call is evidence even if the independently loaded summary fails.
  const steps = timeline.data ?? [];
  const hasCallCoverage =
    hasCallSummary(session) || steps.some((step) => step.detail.kind === "llm_call");
  const needsTurnCosts = tab === "cost" && hasCallCoverage;
  const turnCosts = useQuery({
    ...getTurnCostsQueryOptions(sessionId),
    enabled: needsTurnCosts,
    staleTime: SESSION_FRESH_MS,
    refetchOnWindowFocus: "always",
  });
  useEveryPage(timeline);
  useEveryPage(messages);
  const changedMessages = useSessionLive({
    sessionId,
    treeId: session?.root_session_id ?? null,
    fetchNextMessages: messages.fetchNextPage,
    openFeed: openLiveFeed,
  });
  // Facts a hover read moments ago aren't read again on mount, so they are the baseline.
  const [isFreshAtMount] = useState(!detail.isStale);
  useRereadOnSettle(
    detail.isFetchedAfterMount || isFreshAtMount ? session?.settled_at : undefined,
    [timeline.refetch, messages.refetch, ...(needsTurnCosts ? [turnCosts.refetch] : [])],
  );

  // What the tabs share: each turn's figures from the timeline, and from the conversation each
  // turn's prompt and each tool call's arguments. Each is empty until its query loads, and each tab
  // shows that query's own loading or failure.
  const turns = turnFacts(steps, runningUntilMs, session);
  const completeSteps = wholeTimelineSteps(timeline);
  // A later page may hold calls for an earlier turn. Keep its step available without partial totals.
  const turnsById = new Map(
    completeSteps === undefined ? [] : turns.map((turn) => [turn.step.id, turn]),
  );
  const turnStarters =
    completeSteps === undefined
      ? null
      : {
          person: completeSteps.filter(
            (step) => step.detail.kind === "turn" && step.detail.started_by === "person",
          ).length,
          harness: completeSteps.filter(
            (step) => step.detail.kind === "turn" && step.detail.started_by === "harness",
          ).length,
          unknown: completeSteps.filter(
            (step) => step.detail.kind === "turn" && step.detail.started_by === null,
          ).length,
        };
  const thread = messages.data === undefined ? null : conversation(messages.data);
  const prompts = new Map(
    (thread?.turns ?? []).flatMap((turn) => {
      const prompt = turnPrompt(turn);
      return turn.turnId === null || prompt === null ? [] : [[turn.turnId, prompt] as const];
    }),
  );
  const context: StepContext = {
    turnNumbers: new Map(turns.map((turn) => [turn.step.id, turn.number])),
    prompts,
    toolArguments: new Map(
      [...toolUses(messages.data ?? [])].map(([id, call]) => [id, toolArguments(call.input)]),
    ),
  };
  const treeNodes = detail.data === undefined ? undefined : rootTree(detail.data.data).nodes;
  const parent =
    session?.relation === "fork"
      ? detail.data?.data.fork_parent
      : treeNodes?.find((node) => node.session.id === session?.parent_session_id)?.session;
  const parentTitle = parent == null ? null : givenName(parent);
  const adjacent = useAdjacentSessions(session, treeNodes);
  const adjacentLabels = ADJACENT_LABELS[adjacent.list];
  // The tab bar's right end, where the open tab puts its controls.
  const [tabActions, setTabActions] = useState<HTMLElement | null>(null);
  // The step the Timeline selects and scrolls to, picked on another tab; a new object for each
  // pick, so picking the same step again selects it again.
  const [pickedStep, setPickedStep] = useState<{ readonly id: string } | null>(null);
  const paneTab = useDeferredValue(tab);
  // The panes opened so far, which stay mounted while hidden.
  const [visited, setVisited] = useState<ReadonlySet<SessionTab>>(() => new Set([paneOf(paneTab)]));
  if (!visited.has(paneOf(paneTab))) setVisited(new Set([...visited, paneOf(paneTab)]));
  const { rootRef: tabsRef, remember: rememberTabScroll } = useTabScroll(paneTab);
  const navigateToTab = (next: SessionTab) => {
    rememberTabScroll();
    // A failed navigation renders in the route's error component.
    void navigate({
      search: (previous) => ({ ...previous, tab: next === "conversation" ? undefined : next }),
    });
  };
  const showTab = (next: SessionTab) => {
    setPickedStep(null);
    navigateToTab(next);
  };
  const openStep = (stepId: string) => {
    setPickedStep({ id: stepId });
    navigateToTab("timeline");
  };
  const openSession = (target: AdjacentSession) => {
    if (target.status !== "found") return;
    // A failed navigation renders in the route's error component.
    void navigate({
      to: "/sessions/$sessionId",
      params: { sessionId: target.sessionId },
      search: true,
    });
  };
  const { hasSingleKeyShortcuts } = useAppearance();
  useHotkeys([
    {
      hotkey: "[",
      callback: () => openSession(adjacent.above),
      options: { meta: { name: adjacentLabels.above.label } },
    },
    {
      hotkey: "]",
      callback: () => openSession(adjacent.below),
      options: { meta: { name: adjacentLabels.below.label } },
    },
    ...SESSION_TABS.map((option) => ({
      hotkey: TAB_HOTKEYS[option],
      callback: () => showTab(option),
      options: { meta: { name: `Show ${TAB_LABELS[option].label}` } },
    })),
  ]);

  // The tab bar follows a click at once; the open tab's content follows in a deferred render. The
  // panes read only the deferred tab, so the click's own render reuses them as they were and
  // paints only the tab bar.
  const panes = (
    <>
      <TabPane current={paneTab} visited={visited} className={SCROLLED_PANE} value="timeline">
        <SessionTimeline
          sessionId={sessionId}
          {...(session === undefined ? {} : { session })}
          messages={messages}
          onCloseSelection={() => setPickedStep(null)}
          timeline={timeline}
          context={context}
          turns={turnsById}
          runningUntilMs={runningUntilMs}
          contextWindowTokens={session?.context_window_tokens ?? null}
          openStep={pickedStep}
          tabHotkeys={SESSION_TABS.map((option) => TAB_HOTKEYS[option])}
          view={viewOf(paneTab)}
          onViewChange={(view) => showTab(VIEW_TABS[view])}
          pullRequests={(session?.artifacts ?? []).filter(
            (artifact) => artifact.kind === "pull_request",
          )}
        />
      </TabPane>
      <TabPane current={paneTab} visited={visited} className={SCROLLED_PANE} value="conversation">
        <SessionConversation
          sessionId={sessionId}
          onOpenStep={openStep}
          messages={messages}
          changedMessages={changedMessages}
          thread={thread}
          steps={new Map(steps.map((step) => [step.id, step]))}
          turns={turnsById}
          isRunning={runningUntilMs !== null}
          actionsSlot={paneTab === "conversation" ? tabActions : null}
        />
      </TabPane>
      <TabPane current={paneTab} visited={visited} value="statistics">
        {!hasCallCoverage ? (
          <RunTable
            view="statistics"
            timeline={timeline}
            turns={turns}
            turnCount={session?.turn_count ?? null}
            onOpenStep={openStep}
          />
        ) : (
          <SessionStatistics
            onOpenStep={openStep}
            timeline={timeline}
            turns={turns}
            runningUntilMs={runningUntilMs}
            model={session?.models[0] ?? null}
            contextWindowTokens={session?.context_window_tokens ?? null}
            context={context}
            isChild={session?.parent_session_id != null}
          />
        )}
      </TabPane>
      <TabPane current={paneTab} visited={visited} value="cost">
        {!hasCallCoverage ? (
          <RunTable
            view="cost"
            timeline={timeline}
            turns={turns}
            turnCount={session?.turn_count ?? null}
            onOpenStep={openStep}
          />
        ) : (
          <SessionCost
            harness={session?.harness ?? null}
            turnCosts={turnCosts}
            timeline={timeline}
            runningUntilMs={runningUntilMs}
            contextWindowTokens={session?.context_window_tokens ?? null}
            isChild={session?.parent_session_id != null}
            onOpenStep={openStep}
          />
        )}
      </TabPane>
      <TabPane current={paneTab} visited={visited} className={SCROLLED_PANE} value="tail">
        <SessionTail
          timeline={timeline}
          context={context}
          runningUntilMs={runningUntilMs}
          endedAt={session?.end ?? null}
          lastActiveAt={session?.last_activity_at ?? null}
          readAtMs={detail.dataUpdatedAt}
          onOpenStep={openStep}
        />
      </TabPane>
      <TabPane current={paneTab} visited={visited} value="tree">
        <SessionTree sessionId={sessionId} detail={detail} />
      </TabPane>
    </>
  );
  const openPane = paneOf(paneTab);
  const isPane = openPane === "timeline" || openPane === "conversation" || openPane === "tail";
  return (
    // The page's landmark; the shell's `#main` around it is the skip link's target.
    <main className={cn("flex min-w-0 flex-col page-grid", isPane && "h-page-fill min-h-min")}>
      <h1 className="sr-only">{session === undefined ? "Session" : sessionName(session)}</h1>
      {/* The header bar carries the page's place and its buttons (web/DESIGN.md "Page layout"):
          "Sessions › id", then the arrows, Copy link and the export before the time button. */}
      <HeaderCrumbs>
        {/* On phones keep the page name and actions, leaving out the session id. */}
        <ChevronRightIcon
          aria-hidden="true"
          className="size-3.25 shrink-0 text-muted-foreground max-sm:hidden"
        />
        <TruncatedText
          tip={sessionId}
          className="font-mono text-xs text-muted-foreground max-sm:hidden"
        >
          {sessionId.slice(0, SHORT_ID_LENGTH)}
        </TruncatedText>
        <TipButton
          className="max-sm:hidden"
          size="icon-xs"
          label="Copy the session id"
          onClick={() => {
            // copyText reports a denied write in a toast.
            void copyText(sessionId, "Session ID");
          }}
        >
          <CopyIcon aria-hidden="true" />
        </TipButton>
      </HeaderCrumbs>
      <HeaderActions>
        <AdjacentLink session={adjacent.above} {...adjacentLabels.above} hotkey="[">
          <ArrowUpIcon aria-hidden="true" />
        </AdjacentLink>
        <AdjacentLink session={adjacent.below} {...adjacentLabels.below} hotkey="]">
          <ArrowDownIcon aria-hidden="true" />
        </AdjacentLink>
        <Button
          size="icon-phone"
          onClick={() => {
            // copyText reports a denied write in a toast.
            void copyText(globalThis.location.href, "Link");
          }}
        >
          <LinkIcon aria-hidden="true" data-icon="inline-start" />
          <span className="max-sm:sr-only">Copy link</span>
        </Button>
        <Button size="icon-phone" onClick={() => downloadFile(getSessionMarkdownUrl(sessionId))}>
          <DownloadIcon aria-hidden="true" data-icon="inline-start" />
          <span className="max-sm:sr-only">Export Markdown</span>
        </Button>
      </HeaderActions>
      <Tabs
        ref={tabsRef}
        // The section grid: the session's facts, then the tab's sections, one seam apart.
        spacing="sections"
        className={cn("min-w-0", isPane && "min-h-0 flex-1")}
        value={paneOf(tab)}
        onValueChange={(value) => {
          const next = SESSION_TABS.find((candidate) => candidate === value);
          if (next !== undefined) showTab(next);
        }}
      >
        <SessionHeader
          sessionId={sessionId}
          detail={detail}
          parentTitle={parentTitle}
          turnStarters={turnStarters}
          turnCosts={
            completeSteps === undefined
              ? null
              : turns.map((turn) =>
                  turn.calls === null || turn.calls.unpricedLineCount > 0
                    ? null
                    : basisAmount(dollarAmounts(turn.calls.cost), basis),
                )
          }
          firstErrorId={completeSteps?.find(isRequestError)?.id ?? null}
          commitCount={completeSteps?.filter(isCommit).length ?? null}
          onOpenStep={openStep}
          onShowCost={() => showTab("cost")}
          tabActionsRef={setTabActions}
          tabs={
            <TabsList>
              {SESSION_TABS.filter((option) => option !== "flame").map((option) => {
                const { label, Icon } = TAB_LABELS[option];
                return (
                  <TabsTrigger
                    key={option}
                    value={option}
                    id={tabId(option)}
                    // A panel is drawn once its tab is first opened, so only then can a tab name it.
                    aria-controls={visited.has(option) ? tabPanelId(option) : undefined}
                    aria-keyshortcuts={hasSingleKeyShortcuts ? TAB_HOTKEYS[option] : undefined}
                  >
                    {option === "tail" && runningUntilMs !== null ? (
                      <LiveDot />
                    ) : (
                      <Icon aria-hidden="true" />
                    )}
                    {/* The label keeps its bold width while inactive, so picking a tab moves none of
                        the others. */}
                    <span className="grid">
                      <span
                        aria-hidden="true"
                        className="invisible col-start-1 row-start-1 font-medium"
                      >
                        {label}
                      </span>
                      <span className="col-start-1 row-start-1">{label}</span>
                    </span>
                    {option === "conversation" && (
                      <span className="min-w-6 text-left font-normal text-muted-foreground tabular-nums">
                        {thread !== null && (
                          <>
                            <span className="sr-only">, </span>
                            {formatValue(thread.turns.length, "count")}
                            <span className="sr-only">
                              {" "}
                              {thread.turns.length === 1 ? "turn" : "turns"}
                            </span>
                          </>
                        )}
                      </span>
                    )}
                    {option === "tail" && runningUntilMs !== null && (
                      <span className="sr-only">, running</span>
                    )}
                  </TabsTrigger>
                );
              })}
            </TabsList>
          }
        />
        {panes}
      </Tabs>
    </main>
  );
}
