import type { MessageOutput, TimelineStepOutput } from "@scry/api/model";
import type { ComponentProps } from "react";
import { harnessName } from "#/lib/harness";
import { contentNote, isBlocksMessage, isModelReply, messageSource } from "./conversation-entries";
import { BlockView } from "./block-view";
import type { SessionConversation } from "./session-conversation";
import { MessagesRead } from "./messages-read";
import { toolUseName } from "./session-steps";

interface CallResponseProps {
  sessionId: string;
  step: TimelineStepOutput;
  /** The session's harness; null while the session hasn't loaded. */
  harness: string | null;
  /** The session's steps by id, which name the tool calls the response makes. */
  steps: ReadonlyMap<string, TimelineStepOutput>;
  messages: ComponentProps<typeof SessionConversation>["messages"];
}

/** The messages a model call wrote, each naming the call itself, with read gaps kept visible. */
export function CallResponse({ sessionId, step, harness, steps, messages }: CallResponseProps) {
  const written = (messages.data ?? []).filter((message) => message.llm_call_id === step.id);
  const isRead = messages.status === "success" && !messages.hasNextPage;
  return (
    <>
      <p className="panel-title">Response</p>
      {harness === "codex" || harness === "grok-build" ? (
        // Neither conversation log identifies a model call for each message.
        <p className="px-5 panel-section text-xs text-muted-foreground">
          {harnessName(harness)} doesn't record which messages a call wrote
        </p>
      ) : (
        <>
          <MessagesRead messages={messages} subject="the response" />
          {/* Until the session loads, its harness may be one that names no call's messages. */}
          {harness !== null && written.length === 0 && isRead && (
            <p className="px-5 panel-section text-xs text-muted-foreground">
              No response messages found
            </p>
          )}
          {written.length > 0 && (
            <div className="flex flex-col gap-1.5 px-5 panel-section">
              {written.map((message) => (
                <ResponseMessage
                  key={message.id}
                  sessionId={sessionId}
                  message={message}
                  steps={steps}
                />
              ))}
            </div>
          )}
        </>
      )}
    </>
  );
}

/**
 * One message a call wrote: its blocks, each tool call named as the conversation names it, or a
 * line saying why its content isn't shown.
 */
function ResponseMessage({
  sessionId,
  message,
  steps,
}: {
  sessionId: string;
  message: MessageOutput;
  steps: ReadonlyMap<string, TimelineStepOutput>;
}) {
  if (!isBlocksMessage(message)) {
    return <p className="text-xs text-muted-foreground">{contentNote(message)}</p>;
  }
  return message.content.blocks.map((block, index) => {
    const key = `${message.id}:${String(index)}`;
    if (block.type !== "tool_use") {
      return (
        <BlockView
          key={key}
          block={block}
          tone={isModelReply(message) ? "reply" : "other"}
          source={messageSource(sessionId, message)}
          isWrappedAtFirst
        />
      );
    }
    return (
      <p key={key} className="font-mono text-xs">
        Called {toolUseName(block, steps)}
      </p>
    );
  });
}
