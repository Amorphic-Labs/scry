import { useCallRequest } from "@scry/api/endpoints/sessions/sessions";
import type {
  CallRequestPageOutput,
  ContentBlockOutput,
  MessageOutput,
  RequestItemOutput,
  TimelineStepOutput,
} from "@scry/api/model";
import { useInfiniteQuery } from "@tanstack/react-query";
import type { UseInfiniteQueryResult } from "@tanstack/react-query";
import { cn } from "cn";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import type { ReactNode } from "react";
import { z } from "zod";
import { countOf, formatValue } from "#/components/charts/format";
import { SecretCode } from "#/components/tool-content/secret-code";
import type { RevealSource } from "#/components/tool-content/secret-text";
import { Button } from "#/components/ui/button";
import { harnessName } from "#/lib/harness";
import { indentedJson } from "#/lib/tool-arguments";
import { BlockView } from "./block-view";
import type { TextTone } from "./block-view";
import {
  contentNote,
  isBlocksMessage,
  isModelReply,
  messageSource,
  requestPartSource,
  requestSettingsSource,
  resultSource,
} from "./conversation-entries";
import type { ToolResult } from "./conversation-entries";
import { Disclosure } from "./disclosure";
import { ReadFailure } from "./read-failure";
import { REQUEST_HEAD_PARAMS, requestMessagesOptions } from "./session-queries";
import type { FirstCallRequestPage } from "./session-queries";
import { toolUseName } from "./session-steps";

/** Why Claude Code didn't record a request, in plain words. */
const NOT_RECORDED_REASONS = {
  no_record: "this Claude Code version writes none",
  not_written: "Claude Code refused to write it",
} as const satisfies Record<
  Extract<CallRequestPageOutput, { status: "not_recorded" }>["reason"],
  string
>;

/** Why no stored record resolves a request's message, in plain words. */
const UNRESOLVED_REASONS = {
  pending: "Not linked to the session's records yet",
  not_found: "Message not found in the session's records",
} as const satisfies Record<Extract<RequestItemOutput, { kind: "unresolved" }>["reason"], string>;

/** Each message role's display name. */
const ROLE_NAMES = {
  user: "User",
  assistant: "Assistant",
  system: "System",
  developer: "Developer",
} as const satisfies Record<MessageOutput["role"], string>;

/** The tools a request sent, as Anthropic's Messages API lists them; only the name is read. */
const toolListSchema = z.array(z.looseObject({ name: z.string() }));

/** A system prompt as Anthropic's Messages API takes it: one text, or text blocks. */
const systemPromptSchema = z.union([z.string(), z.array(z.looseObject({ text: z.string() }))]);

/** `text` parsed as JSON, or undefined where it isn't JSON. */
function parsedJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    // Stored text that doesn't parse shows as stored, rather than failing the inspector.
    return undefined;
  }
}

/** A system prompt's text, its blocks a blank line apart; `indentedJson` for any other form. */
function systemPromptText(json: string): string {
  const system = systemPromptSchema.safeParse(parsedJson(json));
  if (!system.success) return indentedJson(json);
  return typeof system.data === "string"
    ? system.data
    : system.data.map((block) => block.text).join("\n\n");
}

interface CallRequestProps {
  sessionId: string;
  /** The model-call step's id. */
  callId: string;
  /** The session's harness; null while the session hasn't loaded. */
  harness: string | null;
  /** The session's steps by id, which name the tools the request's messages call. */
  steps: ReadonlyMap<string, TimelineStepOutput>;
}

/**
 * What a model call sent, as Claude Code recorded it: the system prompt, tools and settings
 * folded, the messages it repeated from the request before it folded behind their count, and its
 * own messages open. Only Claude Code records requests, and while the session's harness is
 * unknown nothing claims the request is missing.
 */
export function CallRequest({ sessionId, callId, harness, steps }: CallRequestProps) {
  return (
    <>
      <p className="panel-title">Sent</p>
      {harness === "claude-code" && (
        <SentRequest sessionId={sessionId} callId={callId} steps={steps} />
      )}
      {harness !== null && harness !== "claude-code" && (
        <p className="px-5 panel-section text-xs text-muted-foreground">
          {harnessName(harness)} records no request content
        </p>
      )}
    </>
  );
}

/** A Claude Code call's request, read from its first page, or why Claude Code didn't record it. */
function SentRequest({
  sessionId,
  callId,
  steps,
}: {
  sessionId: string;
  callId: string;
  steps: ReadonlyMap<string, TimelineStepOutput>;
}) {
  const firstPage = useCallRequest(sessionId, callId, REQUEST_HEAD_PARAMS);
  switch (firstPage.status) {
    case "pending":
      return (
        <output className="block px-5 panel-section text-xs">Loading what the call sent…</output>
      );
    case "error":
      return (
        <ReadFailure
          subject="What the call sent"
          isPartial={false}
          onRetry={() => {
            // Query keeps any retry failure visible in this same alert.
            void firstPage.refetch();
          }}
        />
      );
    case "success": {
      const request = firstPage.data.data;
      if (request.status !== "recorded") {
        return (
          <p className="px-5 panel-section text-xs text-muted-foreground">
            Claude Code didn&apos;t record this request: {NOT_RECORDED_REASONS[request.reason]}
          </p>
        );
      }
      if (!("head" in request)) {
        throw new Error(`the first page of call ${callId}'s request carries no head`);
      }
      return (
        <RecordedRequestView
          sessionId={sessionId}
          callId={callId}
          request={request}
          steps={steps}
        />
      );
    }
    default: {
      const unknown: never = firstPage;
      throw new Error(
        `cannot show the read of call ${callId}'s request ${JSON.stringify(unknown)}`,
      );
    }
  }
}

/** A recorded request: its system prompt, tools, settings and earlier messages folded, its own open. */
function RecordedRequestView({
  sessionId,
  callId,
  request,
  steps,
}: {
  sessionId: string;
  callId: string;
  request: FirstCallRequestPage;
  steps: ReadonlyMap<string, TimelineStepOutput>;
}) {
  const {
    head: { shape, settings, withheld },
    own_from: ownFrom,
    total,
  } = request;
  const shapeSource =
    shape === null ? null : requestPartSource(sessionId, shape.part_id, shape.revision);
  const settingsSource = settings === null ? null : requestSettingsSource(sessionId, settings);
  return (
    <div className="panel-section">
      {shape?.system != null && shapeSource !== null && (
        <JsonFold
          label="System prompt"
          json={shape.system}
          showJson={systemPromptText}
          source={shapeSource}
        />
      )}
      {shape?.tools != null && shapeSource !== null && (
        <ToolsFold tools={shape.tools} source={shapeSource} />
      )}
      {settings?.params != null && settingsSource !== null && (
        <JsonFold
          label="Settings"
          json={settings.params}
          showJson={indentedJson}
          source={settingsSource}
        />
      )}
      {settings?.cache_control != null && settingsSource !== null && (
        <JsonFold
          label="Cache control"
          json={settings.cache_control}
          showJson={indentedJson}
          source={settingsSource}
        />
      )}
      {withheld.length > 0 && (
        <p className="px-5 py-2 text-xs text-muted-foreground">
          Left out of Claude Code&apos;s record: {withheld.join(", ")}
        </p>
      )}
      {ownFrom > 0 && (
        <Disclosure
          className="min-w-0"
          renderSummary={({ isOpen }) => (
            <FoldSummary isOpen={isOpen}>
              {countOf(ownFrom, "earlier message")}, as sent
            </FoldSummary>
          )}
        >
          <RequestMessages
            sessionId={sessionId}
            callId={callId}
            start={0}
            end={ownFrom}
            steps={steps}
          />
        </Disclosure>
      )}
      {ownFrom < total ? (
        <RequestMessages
          sessionId={sessionId}
          callId={callId}
          start={ownFrom}
          end={total}
          steps={steps}
        />
      ) : (
        <p className="border-t border-line px-5 pt-2 text-xs text-muted-foreground">
          No messages of its own
        </p>
      )}
    </div>
  );
}

/** A folded row's summary: a chevron that turns as it opens, and its label. */
function FoldSummary({
  isOpen,
  isNested = false,
  children,
}: {
  isOpen: boolean;
  isNested?: boolean;
  children: ReactNode;
}) {
  return (
    <summary
      className={cn(
        "flex h-8 cursor-default items-center gap-1.5 px-5 text-xs text-muted-foreground hover:bg-accent",
        isNested && "pl-10",
      )}
    >
      <ChevronRightIcon
        aria-hidden="true"
        className={cn("size-3.5 shrink-0 transition-transform", isOpen && "rotate-90")}
      />
      <span className="min-w-0 truncate">{children}</span>
    </summary>
  );
}

/** A folded row that opens to `json` as code, its secrets revealed from `source`. */
function JsonFold({
  label,
  json,
  showJson,
  source,
  isNested = false,
}: {
  label: string;
  json: string;
  /** How the code shows `json`, the masked or revealed JSON text. */
  showJson: (json: string) => string;
  source: RevealSource;
  isNested?: boolean;
}) {
  return (
    <Disclosure
      className="min-w-0"
      renderSummary={({ isOpen }) => (
        <FoldSummary isOpen={isOpen} isNested={isNested}>
          {label}
        </FoldSummary>
      )}
    >
      <SecretCode code={json} showJson={showJson} source={source} isWrappedAtFirst />
    </Disclosure>
  );
}

/**
 * The tools a request sent, folded behind their count, each opening to its JSON; the whole list as
 * JSON where it isn't a list of named tools.
 */
function ToolsFold({ tools, source }: { tools: string; source: RevealSource }) {
  const list = toolListSchema.safeParse(parsedJson(tools));
  if (!list.success) {
    return <JsonFold label="Tools" json={tools} showJson={indentedJson} source={source} />;
  }
  return (
    <Disclosure
      className="min-w-0"
      renderSummary={({ isOpen }) => (
        <FoldSummary isOpen={isOpen}>{countOf(list.data.length, "tool")}</FoldSummary>
      )}
    >
      {list.data.map((tool) => (
        // Each tool's JSON keeps its masked placeholders, which index the shape's secrets.
        <JsonFold
          key={tool.name}
          label={tool.name}
          json={JSON.stringify(tool)}
          showJson={indentedJson}
          source={source}
          isNested
        />
      ))}
    </Disclosure>
  );
}

/**
 * The request's messages from index `start` up to `end`, read a page at a time: the first on
 * mount, each later one on "Load more".
 */
function RequestMessages({
  sessionId,
  callId,
  start,
  end,
  steps,
}: {
  sessionId: string;
  callId: string;
  start: number;
  end: number;
  steps: ReadonlyMap<string, TimelineStepOutput>;
}) {
  const read = useInfiniteQuery(requestMessagesOptions(sessionId, callId, { start, end }));
  return (
    <>
      {read.data?.map((item) => (
        <RequestMessage key={item.index} sessionId={sessionId} item={item} steps={steps} />
      ))}
      <PagesRead read={read} count={end - start} />
    </>
  );
}

/**
 * Where the read of `count` messages a page at a time stands: loading, failed with a retry, or a
 * "Load more" while pages remain; nothing once every page is read.
 */
function PagesRead({
  read,
  count,
}: {
  read: UseInfiniteQueryResult<readonly unknown[], unknown>;
  count: number;
}) {
  switch (read.status) {
    case "pending":
      return <output className="block px-5 py-2 text-xs">Loading messages…</output>;
    case "error":
      return (
        <ReadFailure
          subject="Messages"
          isPartial={read.data !== undefined}
          onRetry={() => {
            // A failed later page reads again from where the shown ones end; a failed first page
            // reads again from the start. Query keeps any failure visible in this same alert.
            void (read.data === undefined ? read.refetch() : read.fetchNextPage());
          }}
        />
      );
    case "success":
      return read.hasNextPage ? (
        <p className="flex items-center gap-2 border-t border-line px-5 py-2 text-xs text-muted-foreground">
          <Button
            size="xs"
            loading={read.isFetchingNextPage}
            onClick={() => {
              // A failure shows in this list's own alert.
              void read.fetchNextPage();
            }}
          >
            Load more
          </Button>
          {formatValue(read.data.length, "count")} of {countOf(count, "message")} shown
        </p>
      ) : null;
    default: {
      const unknown: never = read;
      throw new Error(`cannot show the read of a request's messages ${JSON.stringify(unknown)}`);
    }
  }
}

/** One message of a request: the transcript lines or blob that hold it, or why none does. */
function RequestMessage({
  sessionId,
  item,
  steps,
}: {
  sessionId: string;
  item: RequestItemOutput;
  steps: ReadonlyMap<string, TimelineStepOutput>;
}) {
  switch (item.kind) {
    case "transcript":
      return (
        <SentMessage role={item.role}>
          {item.messages.map((message) =>
            isBlocksMessage(message) ? (
              <SentBlocks
                key={message.id}
                blocks={message.content.blocks}
                tone={isModelReply(message) ? "reply" : "other"}
                source={messageSource(sessionId, message)}
                steps={steps}
              />
            ) : (
              <p key={message.id} className="px-5 text-xs text-muted-foreground">
                {contentNote(message)}
              </p>
            ),
          )}
        </SentMessage>
      );
    case "blob":
      return (
        <SentMessage role={item.role}>
          <SentBlocks
            blocks={item.blocks}
            tone={item.role === "assistant" ? "reply" : "other"}
            source={requestPartSource(sessionId, item.part_id, item.revision)}
            steps={steps}
          />
        </SentMessage>
      );
    case "unresolved":
      return (
        <p className="border-t border-line px-5 py-2 text-xs text-muted-foreground">
          {UNRESOLVED_REASONS[item.reason]}
        </p>
      );
    // No stored request names it, so nothing stored can hold it.
    case "unnamed":
      return (
        <p className="border-t border-line px-5 py-2 text-xs text-muted-foreground">
          {UNRESOLVED_REASONS.not_found}
        </p>
      );
    default: {
      const unknown: never = item;
      throw new Error(`cannot draw request message ${JSON.stringify(unknown)}`);
    }
  }
}

/** A request's message under its role's name, or "Message" where its role is unknown (null). */
function SentMessage({
  role,
  children,
}: {
  role: MessageOutput["role"] | null;
  children: ReactNode;
}) {
  const name = role === null ? "Message" : ROLE_NAMES[role];
  return (
    <article aria-label={name} className="flex min-w-0 flex-col gap-1.5 border-t border-line py-2">
      <p className="px-5 text-xs font-medium text-muted-foreground">{name}</p>
      {children}
    </article>
  );
}

/** A message's blocks, each tool call named as the response names it, revealed from `source`. */
function SentBlocks({
  blocks,
  tone,
  source,
  steps,
}: {
  blocks: readonly ContentBlockOutput[];
  /** How the blocks' text reads: a reply for a model's message, else as sent. */
  tone: TextTone;
  /** The content row that holds the blocks. */
  source: RevealSource;
  steps: ReadonlyMap<string, TimelineStepOutput>;
}) {
  return blocks.map((block, index) => {
    // A message's blocks never reorder, so a block's place is its identity.
    const key = String(index);
    switch (block.type) {
      case "tool_use":
        return (
          <p key={key} className="px-5 font-mono text-xs">
            Called {toolUseName(block, steps)}
          </p>
        );
      case "tool_result":
        return <SentResult key={key} result={block} holder={source} />;
      case "text":
      case "thinking":
      case "image":
      case "other":
        return (
          <div key={key} className="min-w-0 px-5">
            <BlockView block={block} tone={tone} source={source} isWrappedAtFirst />
          </div>
        );
      default: {
        const unknown: never = block;
        throw new Error(`cannot draw sent block ${JSON.stringify(unknown)}`);
      }
    }
  });
}

/** A tool's result a request sent back to the model, as code, or a note while it isn't stored. */
function SentResult({ result, holder }: { result: ToolResult; holder: RevealSource }) {
  return (
    <>
      <p className="px-5 text-xs text-muted-foreground">
        {result.is_error ? "Result, an error" : "Result"}
      </p>
      {result.content.kind === "unstored" ? (
        <p className="px-5 text-xs text-muted-foreground">Result not stored yet</p>
      ) : (
        <SecretCode
          code={result.content.text}
          source={resultSource(result.content, holder)}
          isWrappedAtFirst
        />
      )}
    </>
  );
}
