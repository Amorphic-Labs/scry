import type { MessageOutput, TimelineStepOutput } from "@scry/api/model";
import type { ComponentProps } from "react";
import { isBlocksMessage, messageSource, resultSource } from "./conversation-entries";
import type { BlocksMessage, ToolResult, ToolUse } from "./conversation-entries";
import { ToolBody } from "#/components/tool-content/tool-body";
import type { SessionConversation } from "./session-conversation";
import { callInput } from "#/lib/tool-arguments";
import { MessagesRead } from "./messages-read";

interface StoredBlock<T> {
  readonly block: T;
  readonly message: BlocksMessage;
}

interface ToolContentIndex {
  readonly calls: ReadonlyMap<string, StoredBlock<ToolUse>>;
  readonly results: ReadonlyMap<string, StoredBlock<ToolResult>>;
}

/** Exact stored tool IDs only; blocks retain their original message for secret reveal. */
export function toolContentIndex(messages: readonly MessageOutput[]): ToolContentIndex {
  const calls = new Map<string, StoredBlock<ToolUse>>();
  const results = new Map<string, StoredBlock<ToolResult>>();
  for (const message of messages) {
    if (!isBlocksMessage(message)) continue;
    for (const block of message.content.blocks) {
      if (block.type === "tool_use" && block.tool_call_id !== null) {
        calls.set(block.tool_call_id, { block, message });
      } else if (block.type === "tool_result" && block.tool_call_id !== null) {
        results.set(block.tool_call_id, { block, message });
      }
    }
  }
  return { calls, results };
}

interface ToolContentProps {
  sessionId: string;
  step: TimelineStepOutput;
  content: ToolContentIndex;
  messages: ComponentProps<typeof SessionConversation>["messages"];
  isRunning: boolean;
}

/** Arguments and results already served for this exact tool call, with read gaps kept visible. */
export function ToolContent({ sessionId, step, content, messages, isRunning }: ToolContentProps) {
  const call = content.calls.get(step.id);
  const result = content.results.get(step.id);
  const tool = step.detail.kind === "tool_call" ? step.detail : null;
  return (
    <>
      <MessagesRead messages={messages} subject="tool content" />
      <p className="panel-title">
        {call === undefined ? "Arguments" : callInput(tool, call.block.input).label}
      </p>
      {call === undefined ? (
        <p className="px-5 panel-section text-xs text-muted-foreground">No arguments found</p>
      ) : (
        <>
          {call.block.input === "" && (
            <p className="px-5 pb-2 text-xs text-muted-foreground">Empty arguments</p>
          )}
          <ToolBody
            tool={tool}
            kind="input"
            isWrappedAtFirst
            isTitled
            code={call.block.input}
            source={messageSource(sessionId, call.message)}
          />
        </>
      )}
      <p className="panel-title">
        {result?.block.is_error === true ? "Result, an error" : "Result"}
      </p>
      {result === undefined && (
        <p className="px-5 panel-section text-xs text-muted-foreground">
          {isRunning && step.end === null && (step.status === "unknown" || step.status === "ok")
            ? "Result pending"
            : "No result found"}
        </p>
      )}
      {result !== undefined && result.block.content.kind === "unstored" && (
        <p className="px-5 panel-section text-xs text-muted-foreground">Result not stored yet</p>
      )}
      {result !== undefined && result.block.content.kind !== "unstored" && (
        <>
          {result.block.content.text === "" && (
            <p className="px-5 pb-2 text-xs text-muted-foreground">Empty result</p>
          )}
          <ToolBody
            tool={tool}
            kind="result"
            isWrappedAtFirst
            isTitled
            code={result.block.content.text}
            source={resultSource(result.block.content, messageSource(sessionId, result.message))}
          />
        </>
      )}
    </>
  );
}
