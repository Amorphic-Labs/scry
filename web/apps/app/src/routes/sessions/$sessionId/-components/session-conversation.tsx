import type {
  MessagesQueryError,
  MessagesQueryResult,
} from "@scry/api/endpoints/sessions/sessions";
import type { ContentBlockOutput, MessageOutput, TimelineStepOutput } from "@scry/api/model";
import type { UseInfiniteQueryResult } from "@tanstack/react-query";
import { Link, useLocation } from "@tanstack/react-router";
import { cn } from "cn";
import ArrowUpRightIcon from "lucide-react/icons/arrow-up-right";
import BanIcon from "lucide-react/icons/ban";
import ChartGanttIcon from "lucide-react/icons/chart-gantt";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import ChevronsDownUpIcon from "lucide-react/icons/chevrons-down-up";
import ChevronsUpDownIcon from "lucide-react/icons/chevrons-up-down";
import CircleXIcon from "lucide-react/icons/circle-x";
import CornerLeftUpIcon from "lucide-react/icons/corner-left-up";
import CpuIcon from "lucide-react/icons/cpu";
import ListIcon from "lucide-react/icons/list";
import LockIcon from "lucide-react/icons/lock";
import UserIcon from "lucide-react/icons/user";
import WrenchIcon from "lucide-react/icons/wrench";
import { useEffect, useRef, useState } from "react";
import type { CSSProperties } from "react";
import { createPortal } from "react-dom";
import { countOf, formatClockSeconds, formatCompactDuration } from "#/components/charts/format";
import { Button, buttonVariants } from "#/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { Panel } from "#/components/ui/panel";
import { Skeleton } from "#/components/ui/skeleton";
import type { SkeletonWidth } from "#/components/ui/skeleton";
import type { PanelState } from "#/components/ui/panel";
import { SpendAmount } from "#/components/spend-amount";
import { failedPanel, lastGoodTime } from "#/lib/refresh-failure";
import {
  isModelReply,
  messageSource,
  messageText,
  resultSource,
  turnPrompt,
  turnReply,
  withheldText,
} from "./conversation-entries";
import type {
  BlocksMessage,
  Conversation,
  ConversationEntry,
  ConversationTurn,
  ToolResult,
  ToolUse,
  Withheld,
} from "./conversation-entries";
import { ToolBody } from "#/components/tool-content/tool-body";
import { SecretCode } from "#/components/tool-content/secret-code";
import { BlockView } from "./block-view";
import type { TextTone } from "./block-view";
import { Disclosure } from "./disclosure";
import { isReadingMorePages } from "./session-queries";
import type { ChangedMessagesQuery } from "./session-queries";
import { callInput, toolArguments } from "#/lib/tool-arguments";
import { toolName, toolSummary, turnDurationText } from "./session-steps";
import type { TurnFacts } from "./session-steps";
import { StepIcon } from "./step-icon";
import { TreeRow } from "#/components/ui/tree-row";
import { TruncatedText } from "#/components/ui/truncated-text";
import { TurnRail } from "./turn-rail";
import type { RailTurn } from "./turn-rail";
import { WarningSlot, WarningTip } from "#/components/ui/info-tip";

type MessagesQuery = UseInfiniteQueryResult<
  MessagesQueryResult["data"]["items"],
  MessagesQueryError
>;

interface SessionConversationProps {
  sessionId: string;
  messages: MessagesQuery;
  /** The read of the messages a normalize pass changed, which the live feed starts. */
  changedMessages: ChangedMessagesQuery;
  /** The messages' main thread, grouped by turn; null until they load. */
  thread: Conversation | null;
  /** The session's steps by id, which a tool call joins by its `tool_call_id`. */
  steps: ReadonlyMap<string, TimelineStepOutput>;
  /** Each turn's figures, by turn id. */
  turns: ReadonlyMap<string, TurnFacts>;
  /** Whether the session is running, so a call with no end recorded is still under way. */
  isRunning: boolean;
  /** Opens the exact recorded turn or tool step in Timeline. */
  onOpenStep: (stepId: string) => void;
  /** The tab bar's right end, where the tab's notes and controls go; null while it isn't drawn. */
  actionsSlot: HTMLElement | null;
}

/**
 * The session read as a conversation: one block per turn under a sticky band of its figures;
 * prompts and responses open, thinking folded, each tool call one line that opens in place and a
 * run of them grouped, injected lines as grey lines and a run of them folded into one, side chains
 * left out unless the session holds nothing else, and withheld content as the fact that it was
 * withheld. The turn rail runs down its right edge.
 */
export function SessionConversation({
  sessionId,
  messages,
  changedMessages,
  thread,
  steps,
  turns,
  isRunning,
  onOpenStep,
  actionsSlot,
}: SessionConversationProps) {
  const conversationRef = useRef<HTMLDivElement>(null);
  const scrollRef = useRef<HTMLElement>(null);
  // A link to a turn lands on it once its page has loaded and drawn it: the router's own scroll to
  // the hash runs before the first page has.
  const hash = useLocation({ select: (location) => location.hash });
  const landedHash = useRef<string | null>(null);
  useEffect(() => {
    if (hash === "" || thread === null || landedHash.current === hash) return;
    const target = document.getElementById(hash);
    if (target === null) return;
    landedHash.current = hash;
    target.scrollIntoView({ block: "start" });
  }, [hash, thread]);
  const turnNumber = (turn: ConversationTurn, index: number) =>
    (turn.turnId === null ? undefined : turns.get(turn.turnId)?.number) ?? index + 1;
  const railTurns: RailTurn[] =
    thread?.turns.map((turn, index) => ({
      elementId: turnElementId(turn),
      number: turnNumber(turn, index),
      prompt: turnPrompt(turn),
      reply: turnReply(turn),
      facts: turn.turnId === null ? null : (turns.get(turn.turnId) ?? null),
    })) ?? [];

  // Caveats about the transcript, in its warning (web/DESIGN.md "States").
  const caveats = [
    ...(thread === null || thread.sidechainCount === 0
      ? []
      : [
          `${countOf(thread.sidechainCount, "side-chain message")} aren't shown; the transcript holds the main agent's messages.`,
        ]),
    ...(isReadingMorePages(messages)
      ? ["The transcript is still loading, so its later turns are missing for now."]
      : []),
  ];
  const expandAll = (isOpen: boolean) => {
    for (const details of conversationRef.current?.querySelectorAll("details") ?? [])
      details.open = isOpen;
  };
  return (
    // The tab's label names it and counts its turns, so the panel draws no title row of its own;
    // its notes and controls sit at the tab bar's right end, there while the transcript loads too.
    <>
      {actionsSlot !== null &&
        createPortal(
          <>
            {/* Its room is kept, so the warning appearing moves no control. */}
            {caveats.length > 0 ? <WarningTip message={caveats.join(" ")} /> : <WarningSlot />}
            <Button variant="ghost" onClick={() => expandAll(true)}>
              <ChevronsUpDownIcon aria-hidden="true" />
              Expand all
            </Button>
            {/* The last control's glyphs end on the content edge; its hover box hangs past it. */}
            <Button
              variant="ghost"
              className={railTurns.length > 1 ? "min-[1100px]:-mr-2.5" : "-mr-2.5"}
              onClick={() => expandAll(false)}
            >
              <ChevronsDownUpIcon aria-hidden="true" />
              Collapse all
            </Button>
            {railTurns.length > 1 && <TurnMenu turns={railTurns} />}
          </>,
          actionsSlot,
        )}
      <Panel
        title="Conversation"
        heading="hidden"
        layout="fill"
        body="flush"
        skeleton={<ConversationSkeleton />}
        state={conversationState(messages, changedMessages, thread)}
      >
        {thread !== null && (
          // The transcript's focus frame stays put while it scrolls.
          <div className="focus-frame flex min-h-0 flex-1">
            <section
              ref={scrollRef}
              data-scroll-frame
              data-tab-scroll
              aria-label="Conversation transcript"
              // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a scrolling region must take focus to scroll by keyboard
              tabIndex={0}
              className="min-h-0 min-w-0 flex-1 overflow-auto"
            >
              <div ref={conversationRef}>
                {thread.turns.map((turn, index) => (
                  <TurnBlock
                    sessionId={sessionId}
                    key={turn.key}
                    turn={turn}
                    number={turnNumber(turn, index)}
                    facts={turn.turnId === null ? null : (turns.get(turn.turnId) ?? null)}
                    steps={steps}
                    results={thread.results}
                    messageOf={thread.messageOf}
                    isRunning={isRunning}
                    onOpenStep={onOpenStep}
                  />
                ))}
              </div>
            </section>
            <TurnRail turns={railTurns} conversationRef={conversationRef} scrollRef={scrollRef} />
          </div>
        )}
      </Panel>
    </>
  );
}

/** The conversation panel's state from the transcript's read and that of its changed messages. */
function conversationState(
  messages: MessagesQuery,
  changedMessages: ChangedMessagesQuery,
  thread: Conversation | null,
): PanelState {
  switch (messages.status) {
    case "pending":
      return { status: "pending" };
    case "error":
      return failedPanel(messages);
    case "success":
      // A failed read of the changed messages leaves the transcript as it was last read, until a
      // read of the list after the failure brings them.
      if (
        changedMessages.status === "error" &&
        changedMessages.errorUpdatedAt > messages.dataUpdatedAt
      ) {
        return {
          ...failedPanel(changedMessages),
          lastGoodTime: lastGoodTime(messages),
        };
      }
      // A session whose every line is on a side chain shows those lines, so only one without
      // messages is empty.
      return thread !== null && thread.turns.length > 0
        ? { status: "success" }
        : { status: "empty", message: "No messages recorded for this session" };
    default: {
      const unknown: never = messages;
      throw new Error(`cannot show messages query ${JSON.stringify(unknown)}`);
    }
  }
}

/** A block of a turn while the transcript loads: its author line and `lines` of text. */
function SkeletonBlock({
  lines,
  isPrompt = false,
}: {
  lines: readonly SkeletonWidth[];
  isPrompt?: boolean;
}) {
  return (
    <div
      data-prompt={isPrompt ? "" : undefined}
      className={cn(
        "flex flex-col gap-1.5 border-t border-line px-5 py-3 [[data-prompt]+&]:border-t-0",
        isPrompt && "border-t-0 border-b bg-prompt-band",
      )}
    >
      <span className="flex h-5 items-center">
        <Skeleton className="h-3 w-24" />
      </span>
      {lines.map((width) => (
        <span key={width} className="flex h-5 items-center">
          <Skeleton className="h-3" width={width} />
        </span>
      ))}
    </div>
  );
}

/**
 * The transcript while it loads, at a loaded turn's layout: its 44px title row, the prompt, a
 * response, a 32px row of tool calls and the closing response, each between its rules.
 */
function ConversationSkeleton() {
  return (
    <div aria-hidden="true">
      {[0, 1].map((turn) => (
        <div key={turn} className="not-first:border-t not-first:border-line">
          <div className="section-head">
            <Skeleton className="h-3 w-12" />
            <Skeleton className="h-3 w-48" />
          </div>
          <SkeletonBlock isPrompt lines={["2/5", "1/4"]} />
          <SkeletonBlock lines={["1/3"]} />
          <div className="flex h-8 items-center border-t border-line px-5">
            <Skeleton className="h-3 w-28" />
          </div>
          <SkeletonBlock lines={["1/2", "1/5"]} />
        </div>
      ))}
    </div>
  );
}

function turnElementId(turn: ConversationTurn): string {
  return `turn-${turn.key}`;
}

/**
 * Below a 1100px window the rail gives the transcript its width back; this menu takes its place,
 * jumping to a turn by its number and prompt.
 */
function TurnMenu({ turns }: { turns: readonly RailTurn[] }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          // Only under 1100px, where the rail hides; a phone shows its icon alone, so the header stays one row.
          <Button variant="ghost" className="-mr-2.5 min-[1100px]:hidden">
            <ListIcon aria-hidden="true" />
            <span className="max-sm:sr-only">Go to turn</span>
            <ChevronDownIcon aria-hidden="true" className="max-sm:hidden" />
          </Button>
        }
      />
      <DropdownMenuContent align="end" className="max-h-80 w-72">
        {turns.map((turn) => (
          <DropdownMenuItem
            key={turn.elementId}
            onClick={() => {
              document.getElementById(turn.elementId)?.scrollIntoView({ block: "start" });
            }}
          >
            <span className="w-6 shrink-0 text-xs text-muted-foreground tabular-nums">
              {turn.number}
            </span>
            <span className="truncate">{turn.prompt ?? `Turn ${String(turn.number)}`}</span>
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/**
 * About how tall `turn` draws: its title row, a row for each run of calls or notes, and its
 * messages' lines at the reading width.
 */
function turnHeightPx(turn: ConversationTurn): number {
  let height = 44;
  for (const entry of turn.entries) {
    if (entry.kind !== "message") {
      height += 33;
      continue;
    }
    height += 50;
    for (const line of messageText(entry.blocks).split("\n")) {
      height += 20 * Math.ceil(line.length / 100);
    }
  }
  return height;
}

interface TurnStyle extends CSSProperties {
  "--height-estimate": string;
}

interface TurnBlockProps {
  sessionId: string;
  turn: ConversationTurn;
  number: number;
  facts: TurnFacts | null;
  steps: ReadonlyMap<string, TimelineStepOutput>;
  results: ReadonlyMap<string, ToolResult>;
  messageOf: Conversation["messageOf"];
  isRunning: boolean;
  onOpenStep: (stepId: string) => void;
}

function TurnBlock({
  sessionId,
  turn,
  number,
  facts,
  steps,
  results,
  messageOf,
  isRunning,
  onOpenStep,
}: TurnBlockProps) {
  const title = turn.turnId === null ? "Outside a turn" : `Turn ${String(number)}`;
  const turnStep = turn.turnId === null ? undefined : steps.get(turn.turnId);
  const isHarnessTurn =
    turnStep?.detail.kind === "turn" && turnStep.detail.started_by === "harness";
  const turnStyle: TurnStyle = { "--height-estimate": `${turnHeightPx(turn)}px` };
  return (
    // Each turn is a block under its own title row, apart from the turn before by one rule, so every
    // block in it sits evenly between two rules and nothing trails its last response.
    <section
      id={turnElementId(turn)}
      aria-label={title}
      style={turnStyle}
      className="draw-near-view not-first:border-t not-first:border-line"
    >
      {/* Sticks to the transcript pane while its turn scrolls past. */}
      <div className="sticky top-0 z-2 section-head gap-4 text-xs">
        <h3 className="shrink-0 text-sm font-medium">{title}</h3>
        {facts !== null && (
          <span className="flex min-w-0 items-center gap-3 text-xs whitespace-nowrap text-muted-foreground tabular-nums max-[1100px]:hidden">
            {facts.calls !== null && (
              <>
                <span>{countOf(facts.calls.count, "model call")}</span>
                <SpendAmount
                  cost={facts.calls.cost}
                  unpricedLineCount={facts.calls.unpricedLineCount}
                  prefix="inline"
                />
              </>
            )}
            <span>{turnDurationText(facts)}</span>
          </span>
        )}
        {facts !== null && facts.errorCount > 0 && (
          <span className="inline-flex items-center gap-1.5 text-critical">
            <CircleXIcon aria-hidden="true" className="size-3.5" />
            {countOf(facts.errorCount, "error")}
          </span>
        )}
        {facts !== null && facts.deniedCount > 0 && (
          <span className="inline-flex items-center gap-1.5 text-warning">
            <BanIcon aria-hidden="true" className="size-3.5" />
            {facts.deniedCount} denied
          </span>
        )}
        {turnStep?.detail.kind === "turn" && (
          <Button
            variant="ghost"
            size="icon"
            // The glyph ends on the content edge; its hover box hangs past it.
            className="-mr-1.5 ml-auto"
            aria-label={`Show ${title.toLowerCase()} in the timeline`}
            onClick={() => onOpenStep(turnStep.id)}
          >
            <ChartGanttIcon aria-hidden="true" />
          </Button>
        )}
      </div>
      {turn.entries.map((entry) => (
        <EntryView
          sessionId={sessionId}
          key={entry.key}
          entry={entry}
          isHarnessTurn={isHarnessTurn}
          steps={steps}
          results={results}
          messageOf={messageOf}
          isRunning={isRunning}
          onOpenStep={onOpenStep}
        />
      ))}
    </section>
  );
}

function EntryView({
  sessionId,
  entry,
  isHarnessTurn,
  steps,
  results,
  messageOf,
  isRunning,
  onOpenStep,
}: {
  sessionId: string;
  entry: ConversationEntry;
  isHarnessTurn: boolean;
  steps: ReadonlyMap<string, TimelineStepOutput>;
  results: ReadonlyMap<string, ToolResult>;
  messageOf: Conversation["messageOf"];
  isRunning: boolean;
  onOpenStep: (stepId: string) => void;
}) {
  switch (entry.kind) {
    case "message":
      return (
        <MessageView
          sessionId={sessionId}
          message={entry.message}
          blocks={entry.blocks}
          readCalls={entry.readCalls}
          isHarnessTurn={isHarnessTurn}
          steps={steps}
          results={results}
          isRunning={isRunning}
        />
      );
    case "calls":
      return (
        <CallRun
          sessionId={sessionId}
          calls={entry.calls}
          steps={steps}
          results={results}
          messageOf={messageOf}
          isRunning={isRunning}
          onOpenStep={onOpenStep}
        />
      );
    case "result":
      return (
        <Disclosure
          className="group/result border-t border-line"
          summary={
            <summary className="flex h-8 cursor-default items-center gap-1.5 px-5 text-xs hover:bg-accent">
              <CornerLeftUpIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />
              A result not matched to a stored tool call
              {entry.result.is_error && <span className="text-critical">error</span>}
            </summary>
          }
        >
          <ResultText sessionId={sessionId} result={entry.result} message={entry.message} />
        </Disclosure>
      );
    case "injected":
      return <InjectedRun messages={entry.messages} />;
    case "withheld":
      return <WithheldMessage message={entry.message} content={entry.content} />;
    default: {
      const unknown: never = entry;
      throw new Error(`cannot draw conversation entry ${JSON.stringify(unknown)}`);
    }
  }
}

/** Who wrote a message, as its line names them. */
function authorLabel(message: MessageOutput, isHarnessTurn: boolean): string {
  switch (message.role) {
    case "user":
      return isHarnessTurn ? "The harness" : "You";
    case "assistant":
      return "Response";
    case "system":
      return "System";
    case "developer":
      return "Developer";
    default: {
      const unknown: never = message.role;
      throw new Error(`cannot name message role ${String(unknown)}`);
    }
  }
}

function MessageView({
  sessionId,
  message,
  blocks,
  readCalls,
  isHarnessTurn,
  steps,
  results,
  isRunning,
}: {
  sessionId: string;
  message: BlocksMessage;
  blocks: readonly ContentBlockOutput[];
  readCalls: readonly ToolUse[];
  isHarnessTurn: boolean;
  steps: ReadonlyMap<string, TimelineStepOutput>;
  results: ReadonlyMap<string, ToolResult>;
  isRunning: boolean;
}) {
  const isPrompt = message.role === "user";
  let tone: TextTone = isModelReply(message) ? "reply" : "other";
  if (isPrompt) tone = isHarnessTurn ? "harness" : "prompt";
  // One object for every block, so a live update formats again only the replies it changed.
  const source = messageSource(sessionId, message);
  return (
    <article
      aria-label={authorLabel(message, isHarnessTurn)}
      // Every block of a turn is one rhythm: 12px inside its rules, 6px between its lines. A prompt
      // sits under its turn's title row and closes with a hairline; what follows it opens without
      // another.
      data-prompt={isPrompt ? "" : undefined}
      className={cn(
        "flex flex-col gap-1.5 border-t border-line px-5 py-3 [[data-prompt]+&]:border-t-0",
        isPrompt && "border-t-0 border-b",
        // The transcript's tones (web/DESIGN.md "Interactions"): a person's prompt on a faint cobalt
        // band, the harness's notes, tool calls and results on the title rows' tone, the replies on
        // the ground at full contrast.
        tone === "prompt" && "bg-prompt-band",
      )}
    >
      <header className="flex h-5 items-center gap-2 text-xs text-muted-foreground">
        {isPrompt &&
          (isHarnessTurn ? (
            <CpuIcon aria-hidden="true" className="size-3.5" />
          ) : (
            <UserIcon aria-hidden="true" className="size-3.5" />
          ))}
        <span className="font-medium text-foreground">{authorLabel(message, isHarnessTurn)}</span>
        <span className="tabular-nums">{formatClockSeconds(Date.parse(message.ts))}</span>
        {message.is_api_error && (
          <span className="inline-flex items-center gap-1 text-critical">
            <CircleXIcon aria-hidden="true" className="size-3.5" />
            API error
          </span>
        )}
      </header>
      {readCalls.length > 0 && (
        <p className="-mx-5 flex min-h-7 flex-wrap items-center gap-1.5 bg-title-row px-5 text-xs text-muted-foreground">
          Read {readCalls.length === 1 ? "the result of" : `${String(readCalls.length)} results:`}
          {readCalls.map((call, index) => {
            const step =
              (call.tool_call_id === null ? undefined : steps.get(call.tool_call_id)) ?? null;
            const result =
              (call.tool_call_id === null ? undefined : results.get(call.tool_call_id)) ?? null;
            const tool = step?.detail.kind === "tool_call" ? step.detail : null;
            const brief = callBrief(step, result, isRunning);
            return (
              <a
                key={call.tool_call_id ?? index}
                href={
                  call.tool_call_id === null ? undefined : `#${callElementId(call.tool_call_id)}`
                }
                className={cn(
                  "inline-flex h-5 items-center gap-1 rounded-sm px-1 text-xs text-muted-foreground tabular-nums hover:bg-active hover:text-foreground",
                  isCallFailed(step, result) && "text-critical",
                )}
              >
                <CornerLeftUpIcon aria-hidden="true" className="size-3.5" />
                {tool === null ? call.name : toolName(tool, toolArguments(call.input))}
                {brief === null ? "" : `, ${brief}`}
              </a>
            );
          })}
        </p>
      )}
      {blocks.map((block, index) => (
        <BlockView
          key={`${message.id}:${String(index)}`}
          block={block}
          tone={tone}
          source={source}
        />
      ))}
    </article>
  );
}

/**
 * A run of lines the harness wrote into a turn, such as system reminders: one line alone, or a
 * quiet "12 harness lines" row that opens in place to every line, so they keep the turn's own
 * messages on screen.
 */
function InjectedRun({ messages }: { messages: readonly BlocksMessage[] }) {
  const lines = messages.map((message) => (
    <InjectedLine key={message.id} message={message} isGrouped={messages.length > 1} />
  ));
  if (messages.length === 1) return lines;
  return (
    <Disclosure
      className="group/injected border-t border-line bg-title-row"
      summary={
        <summary className="flex h-8 cursor-default items-center gap-1.5 px-5 text-xs text-muted-foreground hover:bg-accent">
          <ChevronRightIcon
            aria-hidden="true"
            className="size-3.5 transition-transform group-open/injected:rotate-90"
          />
          <CpuIcon aria-hidden="true" className="size-3.5 shrink-0 text-fg-3" />
          {countOf(messages.length, "harness line")}
        </summary>
      }
    >
      {lines}
    </Disclosure>
  );
}

/** One line the harness wrote; in a folded run, under the run's label. */
function InjectedLine({ message, isGrouped }: { message: BlocksMessage; isGrouped: boolean }) {
  const text = messageText(message.content.blocks);
  return (
    <p
      className={cn(
        "flex h-8 min-w-0 items-center gap-1.5 border-t border-line bg-title-row px-5 text-xs text-muted-foreground",
        isGrouped && "pl-10",
      )}
    >
      <CpuIcon aria-hidden="true" className="size-3.5 shrink-0 text-fg-3" />
      <span className="sr-only">Injected by the harness: </span>
      {/* The whole notice in the shared tooltip. */}
      <TruncatedText tip={<span className="whitespace-pre-wrap">{text}</span>}>
        {text.split("\n")[0] ?? ""}
      </TruncatedText>
    </p>
  );
}

/**
 * Content a harness withheld: the fact, its length and the setting that would capture it, never
 * any content. A lock and an italic line set it apart from a secret scry masked (a click-to-reveal
 * chip) and from a record that never arrived (a gap on Pipeline health).
 */
function WithheldMessage({ message, content }: { message: MessageOutput; content: Withheld }) {
  return (
    <p
      role="note"
      className="flex items-start gap-2 border-t border-line px-5 py-3 text-sm text-muted-foreground italic"
    >
      <LockIcon aria-hidden="true" className="mt-0.5 size-3.5 shrink-0" />
      <span>
        {withheldText(message, content)}; set{" "}
        <code className="rounded-sm bg-muted px-1 font-mono text-xs not-italic">
          {content.setting}
        </code>
      </span>
    </p>
  );
}

function callElementId(toolCallId: string): string {
  return `call-${toolCallId}`;
}

/**
 * Whether a call failed: its step says so, or its result came back an error from a call that was
 * neither denied nor cancelled, since a harness writes a refusal's or an interruption's result as
 * an error too.
 */
function isCallFailed(step: TimelineStepOutput | null, result: ToolResult | null): boolean {
  if (step?.status === "denied" || step?.status === "cancelled") return false;
  return step?.status === "error" || result?.is_error === true;
}

/** A run of tool calls: one line alone, or grouped under "6 tool calls" from two. */
function CallRun({
  sessionId,
  calls,
  steps,
  results,
  messageOf,
  isRunning,
  onOpenStep,
}: {
  sessionId: string;
  calls: readonly ToolUse[];
  steps: ReadonlyMap<string, TimelineStepOutput>;
  results: ReadonlyMap<string, ToolResult>;
  messageOf: Conversation["messageOf"];
  isRunning: boolean;
  onOpenStep: (stepId: string) => void;
}) {
  const joined = calls.map((call) => ({
    call,
    step: (call.tool_call_id === null ? undefined : steps.get(call.tool_call_id)) ?? null,
    result: (call.tool_call_id === null ? undefined : results.get(call.tool_call_id)) ?? null,
  }));
  const lines = joined.map(({ call, step, result }, index) => (
    <CallLine
      sessionId={sessionId}
      key={call.tool_call_id ?? index}
      call={call}
      step={step}
      result={result}
      messageOf={messageOf}
      isRunning={isRunning}
      isGrouped={calls.length > 1}
      onOpenStep={onOpenStep}
    />
  ));
  const failedCount = joined.filter(({ step, result }) => isCallFailed(step, result)).length;
  const deniedCount = joined.filter(({ step }) => step?.status === "denied").length;
  // A short run, or one with a failure or denial, opens; a long clean one stays folded.
  const problemCount = failedCount + deniedCount;
  const [isOpen, setIsOpen] = useState(calls.length < 4 || problemCount > 0);
  // A running session's first failure or denial in the run opens it too; after that the reader's
  // own toggle holds.
  const [lastProblemCount, setLastProblemCount] = useState(problemCount);
  if (problemCount !== lastProblemCount) {
    setLastProblemCount(problemCount);
    if (lastProblemCount === 0) setIsOpen(true);
  }
  if (calls.length === 1) return lines;
  return (
    <details
      open={isOpen}
      onToggle={(event) => setIsOpen(event.currentTarget.open)}
      className="group/run border-t border-line bg-title-row"
    >
      {/* A disclosure inside the turn, as Thinking is: the shared tree row, its chevron on the
          content edge and its guide running down through the calls'. */}
      <summary className="flex h-8 cursor-default items-center gap-1.5 px-5 text-xs hover:bg-accent">
        <TreeRow
          depth={0}
          isExpanded={isOpen}
          icon={<WrenchIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />}
          className="flex-none"
        >
          {countOf(calls.length, "tool call")}
        </TreeRow>
        <span aria-hidden="true" className="inline-flex gap-1 text-muted-foreground">
          {joined.map(({ call, step }, index) =>
            step === null ? (
              <WrenchIcon key={call.tool_call_id ?? index} className="size-3.5" />
            ) : (
              <StepIcon key={step.id} detail={step.detail} className="size-3.5" />
            ),
          )}
        </span>
        {failedCount > 0 && (
          <span className="inline-flex items-center gap-1.5 text-critical">
            <CircleXIcon aria-hidden="true" className="size-3.5" />
            {failedCount} failed
          </span>
        )}
        {deniedCount > 0 && (
          <span className="inline-flex items-center gap-1.5 text-warning">
            <BanIcon aria-hidden="true" className="size-3.5" />
            {deniedCount} denied
          </span>
        )}
      </summary>
      {lines}
    </details>
  );
}

/** The message `block` sits in, which the conversation maps every tool block to. */
function messageOfBlock(
  messageOf: Conversation["messageOf"],
  block: ToolUse | ToolResult,
): BlocksMessage {
  const message = messageOf.get(block);
  if (message === undefined) {
    throw new Error(`cannot find the message of tool block ${String(block.tool_call_id)}`);
  }
  return message;
}

/** The surface a call's row sits on: tinted for a failure or a denial. */
function callSurface(isFailed: boolean, step: TimelineStepOutput | null): string {
  if (isFailed) return "bg-critical-tint";
  return step?.status === "denied" ? "bg-warning-tint" : "bg-title-row";
}

/**
 * One tool call as one line that opens in place, as one surface split by hairlines: its arguments,
 * its result, and the session it started. Its status and duration come from its timeline step.
 */
function CallLine({
  sessionId,
  call,
  step,
  result,
  messageOf,
  isRunning,
  isGrouped,
  onOpenStep,
}: {
  sessionId: string;
  call: ToolUse;
  step: TimelineStepOutput | null;
  result: ToolResult | null;
  messageOf: Conversation["messageOf"];
  isRunning: boolean;
  /** Whether the call sits in a run's group, one step further in. */
  isGrouped: boolean;
  onOpenStep: (stepId: string) => void;
}) {
  const args = toolArguments(call.input);
  const tool = step?.detail.kind === "tool_call" ? step.detail : null;
  const inputLabel = callInput(tool, call.input).label;
  const isFailed = isCallFailed(step, result);
  const verdictClass = cn(isFailed && "text-critical", step?.status === "denied" && "text-warning");
  // What an open call shows starts under its icon, one 20px step in from its chevron.
  const indent = isGrouped ? "pl-15" : "pl-10";
  return (
    <Disclosure
      id={call.tool_call_id === null ? undefined : callElementId(call.tool_call_id)}
      className={cn("group/call scroll-mt-24 border-t border-line", callSurface(isFailed, step))}
      renderSummary={({ isOpen }) => (
        <summary className="flex h-8 min-w-0 cursor-default items-center gap-1.5 px-5 text-xs hover:bg-accent">
          {/* The shared tree row: a grouped call one level in, its guide through the group's chevron. */}
          <TreeRow
            depth={isGrouped ? 1 : 0}
            isExpanded={isOpen}
            icon={
              step === null ? (
                <WrenchIcon aria-hidden="true" className="size-3.5 text-fg-3" />
              ) : (
                <StepIcon detail={step.detail} className={verdictClass || "text-fg-3"} />
              )
            }
            className="flex-1"
          >
            <span className={cn("font-medium", verdictClass)}>
              {tool === null ? call.name : toolName(tool, args)}
            </span>{" "}
            <span
              className={cn(
                "font-mono text-muted-foreground",
                verdictClass !== "" && "text-foreground",
              )}
            >
              {tool === null ? "" : toolSummary(tool, args)}
            </span>
          </TreeRow>
          <span className="ml-auto flex shrink-0 items-center gap-3 pl-2 text-2xs text-muted-foreground tabular-nums">
            {step !== null && step.end !== null && step.status !== "denied" && (
              <span className="max-[1100px]:hidden">
                {formatCompactDuration(Date.parse(step.end) - Date.parse(step.start))}
              </span>
            )}
            <CallVerdict step={step} result={result} isRunning={isRunning} />
          </span>
        </summary>
      )}
    >
      <p
        className={cn(
          "flex h-7 items-center border-t border-line pr-5 text-xs text-muted-foreground",
          indent,
        )}
      >
        {inputLabel}
      </p>
      <ToolBody
        tool={tool}
        kind="input"
        isTitled
        code={call.input}
        source={messageSource(sessionId, messageOfBlock(messageOf, call))}
        inset={indent}
      />
      <div
        className={cn(
          "flex min-h-7 items-center gap-2 border-t border-line pr-5 text-xs text-muted-foreground",
          indent,
        )}
      >
        <span>{resultLabel(call, result)}</span>
        {step !== null && (
          <Button variant="ghost" size="xs" className="ml-auto" onClick={() => onOpenStep(step.id)}>
            <ChartGanttIcon aria-hidden="true" />
            Timeline
          </Button>
        )}
      </div>
      {result !== null &&
        (result.content.kind === "unstored" ? (
          <ResultText
            sessionId={sessionId}
            result={result}
            message={messageOfBlock(messageOf, result)}
          />
        ) : (
          <ToolBody
            tool={tool}
            kind="result"
            inset={indent}
            isTitled
            code={result.content.text}
            source={resultSource(
              result.content,
              messageSource(sessionId, messageOfBlock(messageOf, result)),
            )}
          />
        ))}
      {tool?.spawned_session_id != null && (
        <p className={cn("border-t border-line pt-1.5 pr-5 pb-1", indent)}>
          <Link
            to="/sessions/$sessionId"
            params={{ sessionId: tool.spawned_session_id }}
            className={buttonVariants({ size: "sm" })}
          >
            <ArrowUpRightIcon aria-hidden="true" data-icon="inline-start" />
            Open the session it started
          </Link>
        </p>
      )}
    </Disclosure>
  );
}

/**
 * A call's outcome in a few words: denied, cancelled, its exit code, failed, running while its
 * session runs, or its result's length, unless the server hasn't stored the result yet.
 */
function callBrief(
  step: TimelineStepOutput | null,
  result: ToolResult | null,
  isRunning: boolean,
): string | null {
  const exitCode = step?.detail.kind === "tool_call" ? step.detail.exit_code : null;
  if (step?.status === "denied") return "denied";
  if (step?.status === "cancelled") return "cancelled";
  if (isCallFailed(step, result)) return exitCode === null ? "failed" : `exit ${String(exitCode)}`;
  if (exitCode !== null) return `exit ${String(exitCode)}`;
  if (isRunning && step !== null && step.end === null) return "running";
  if (result === null) return null;
  if (result.content.kind === "unstored") return "not stored yet";
  const { text } = result.content;
  return countOf(text === "" ? 0 : text.split("\n").length, "line");
}

/** `callBrief` at a call's line, a denial and a failure marked by their icons. */
function CallVerdict({
  step,
  result,
  isRunning,
}: {
  step: TimelineStepOutput | null;
  result: ToolResult | null;
  isRunning: boolean;
}) {
  const brief = callBrief(step, result, isRunning);
  if (brief === null) return null;
  if (step?.status === "denied")
    return (
      <span className="inline-flex items-center gap-1 text-warning">
        <BanIcon aria-hidden="true" className="size-3" />
        {brief}
      </span>
    );
  if (isCallFailed(step, result))
    return (
      <span className="inline-flex items-center gap-1 text-critical">
        <CircleXIcon aria-hidden="true" className="size-3" />
        {brief}
      </span>
    );
  return <span>{brief}</span>;
}

/**
 * A result's text, or a note when the server hasn't stored it yet. Its secrets reveal from the
 * tool call's stored result when the text is that, else from `message`, the message holding it.
 */
function ResultText({
  sessionId,
  result,
  message,
}: {
  sessionId: string;
  result: ToolResult;
  message: BlocksMessage;
}) {
  if (result.content.kind === "unstored") {
    return (
      <p className="border-t border-line px-5 py-2 text-xs text-muted-foreground">
        Result not stored yet
      </p>
    );
  }
  return (
    <SecretCode
      code={result.content.text}
      source={resultSource(result.content, messageSource(sessionId, message))}
    />
  );
}

function resultLabel(call: ToolUse, result: ToolResult | null): string {
  if (result !== null) return result.is_error ? "Result, an error" : "Result";
  // A call the API matched to no stored tool call can't be joined to its result here.
  return call.tool_call_id === null ? "No result matched to this call" : "No result recorded";
}
