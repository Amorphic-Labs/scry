import type {
  ContentBlockOutput,
  ContentRevisionOutput,
  MessageContentOutput,
  MessageOutput,
  RequestSettingsOutput,
  ToolResultContentOutput,
} from "@scry/api/model";
import { formatValue } from "#/components/charts/format";
import type { RevealSource } from "#/components/tool-content/secret-text";
import { harnessName } from "#/lib/harness";

/** The model asking for a tool call. */
export type ToolUse = Extract<ContentBlockOutput, { type: "tool_use" }>;

/** A tool call's result, sent back to the model. */
export type ToolResult = Extract<ContentBlockOutput, { type: "tool_result" }>;

/** A message whose harness didn't send its content. */
export type Withheld = Extract<MessageContentOutput, { kind: "withheld" }>;

/** A message a content row holds, whose revision a reveal of its secrets sends. */
export interface BlocksMessage extends MessageOutput {
  readonly content: Extract<MessageContentOutput, { kind: "blocks" }>;
}

/** Whether a content row holds `message`'s blocks; false when unstored or withheld. */
export function isBlocksMessage(message: MessageOutput): message is BlocksMessage {
  switch (message.content.kind) {
    case "blocks":
      return true;
    case "unstored":
    case "withheld":
      return false;
    default: {
      const unknown: never = message.content;
      throw new Error(`cannot read message content ${JSON.stringify(unknown)}`);
    }
  }
}

/** One piece of a turn, as the conversation draws it. */
export type ConversationEntry =
  /** What a person, the model or the harness said: text, thinking, images, other blocks. */
  | {
      readonly kind: "message";
      readonly key: string;
      readonly message: BlocksMessage;
      readonly blocks: readonly ContentBlockOutput[];
      /** For a model's message, the calls whose results it read since its last message. */
      readonly readCalls: readonly ToolUse[];
    }
  /** A run of tool calls with nothing said between them, results joined in. */
  | { readonly kind: "calls"; readonly key: string; readonly calls: readonly ToolUse[] }
  /** A result whose call isn't in the transcript. */
  | {
      readonly kind: "result";
      readonly key: string;
      readonly message: BlocksMessage;
      readonly result: ToolResult;
    }
  /** A run of lines the harness wrote into the conversation, such as system reminders. */
  | {
      readonly kind: "injected";
      readonly key: string;
      readonly messages: readonly BlocksMessage[];
    }
  /** A message the harness didn't send, shown as withheld, never as content. */
  | {
      readonly kind: "withheld";
      readonly key: string;
      readonly message: MessageOutput;
      readonly content: Withheld;
    };

/** One turn's messages, in thread order; `turnId` is null for messages outside every turn. */
export interface ConversationTurn {
  readonly key: string;
  readonly turnId: string | null;
  readonly entries: readonly ConversationEntry[];
}

/** A session's main thread, grouped by turn, with its tool results joined to their calls. */
export interface Conversation {
  readonly turns: readonly ConversationTurn[];
  /** Each tool call's result, by tool call id. */
  readonly results: ReadonlyMap<string, ToolResult>;
  /** The message each tool call and result sits in, whose content row a reveal reads. */
  readonly messageOf: ReadonlyMap<ToolUse | ToolResult, BlocksMessage>;
  /** The messages on side chains, off the main thread, which the conversation leaves out. */
  readonly sidechainCount: number;
}

/** Whether a model wrote `message`: false for an API error, which the harness wrote in its place. */
export function isModelReply(message: MessageOutput): boolean {
  return message.role === "assistant" && !message.is_api_error;
}

function blocksOf(message: MessageOutput): readonly ContentBlockOutput[] {
  return isBlocksMessage(message) ? message.content.blocks : [];
}

/** The tool calls in `messages` that have a stored tool call id, by that id. */
export function toolUses(messages: readonly MessageOutput[]): ReadonlyMap<string, ToolUse> {
  return new Map(
    messages.flatMap((message) =>
      blocksOf(message).flatMap((block) =>
        block.type === "tool_use" && block.tool_call_id !== null
          ? [[block.tool_call_id, block] as const]
          : [],
      ),
    ),
  );
}

// The builder's own forms of a run of calls, a run of injected lines and a turn, which it grows
// in place.
interface CallRun {
  kind: "calls";
  key: string;
  calls: ToolUse[];
}
interface InjectedRun {
  kind: "injected";
  key: string;
  messages: BlocksMessage[];
}
interface TurnDraft {
  key: string;
  turnId: string | null;
  entries: Array<
    Exclude<ConversationEntry, { kind: "calls" | "injected" }> | CallRun | InjectedRun
  >;
}

/**
 * `messages`, in thread order, as the conversation draws them: side chains left out, consecutive
 * messages of one turn together, a run of tool calls with nothing said between them as one entry,
 * as is a run of injected lines, and each result joined to its call. Injected lines count only
 * where `is_injected` is true and the message says something besides tool results, so a harness
 * whose normalizer doesn't store the mark yet shows them as ordinary messages.
 *
 * A side chain is one off its parent's thread: a Claude Code subagent's own session marks every
 * line side chain, so where no message is on a main thread, the side chain is the session's own.
 */
export function conversation(messages: readonly MessageOutput[]): Conversation {
  const hasMainThread = messages.some((message) => !message.is_sidechain);
  const main = hasMainThread ? messages.filter((message) => !message.is_sidechain) : messages;
  const calls = toolUses(main);
  const results = new Map(
    main.flatMap((message) =>
      blocksOf(message).flatMap((block) =>
        block.type === "tool_result" && block.tool_call_id !== null
          ? [[block.tool_call_id, block] as const]
          : [],
      ),
    ),
  );

  const messageOf = new Map(
    main
      .filter(isBlocksMessage)
      .flatMap((message) =>
        message.content.blocks.flatMap((block) =>
          block.type === "tool_use" || block.type === "tool_result"
            ? [[block, message] as const]
            : [],
        ),
      ),
  );

  const turns: TurnDraft[] = [];
  // The calls whose results arrived since the model's last message, which its next one reads.
  let unread: ToolUse[] = [];
  for (const message of main) {
    const last = turns.at(-1);
    const turn =
      last !== undefined && last.turnId === message.turn_id
        ? last
        : { key: message.id, turnId: message.turn_id, entries: [] };
    if (turn !== last) {
      turns.push(turn);
      // A reply reads only results of its own turn: an interrupted turn's results stay unread.
      unread = [];
    }
    const { entries } = turn;

    if (message.content.kind === "withheld") {
      entries.push({ kind: "withheld", key: message.id, message, content: message.content });
      continue;
    }
    if (!isBlocksMessage(message)) continue;
    const said = message.content.blocks.filter(
      (block) => block.type !== "tool_use" && block.type !== "tool_result",
    );
    // Claude Code marks the tool results it writes back injected too: a result joins its call
    // below, and only what the harness said becomes a harness line.
    if (said.length > 0 && message.is_injected === true) {
      const run = entries.at(-1);
      if (run?.kind === "injected") run.messages.push(message);
      else entries.push({ kind: "injected", key: message.id, messages: [message] });
    } else if (said.length > 0) {
      const isModel = message.role === "assistant";
      entries.push({
        kind: "message",
        key: message.id,
        message,
        blocks: said,
        readCalls: isModel ? unread : [],
      });
      if (isModel) unread = [];
    }
    for (const [index, block] of message.content.blocks.entries()) {
      if (block.type === "tool_use") {
        const run = entries.at(-1);
        if (run?.kind === "calls") run.calls.push(block);
        else entries.push({ kind: "calls", key: `${message.id}-${String(index)}`, calls: [block] });
      } else if (block.type === "tool_result") {
        const call = block.tool_call_id === null ? undefined : calls.get(block.tool_call_id);
        if (call === undefined) {
          entries.push({
            kind: "result",
            key: `${message.id}-${String(index)}`,
            message,
            result: block,
          });
        } else {
          unread.push(call);
        }
      }
    }
  }
  return { turns, results, messageOf, sidechainCount: messages.length - main.length };
}

/** What a withheld message's role makes it: a person's prompt, a model's response, or a message. */
function withheldNoun(message: MessageOutput): string {
  switch (message.role) {
    case "user":
      return "prompt";
    case "assistant":
      return "response";
    case "system":
    case "developer":
      return "message";
    default: {
      const unknown: never = message.role;
      throw new Error(`cannot name message role ${String(unknown)}`);
    }
  }
}

/**
 * The fact that a harness withheld a message, without the setting: "Codex didn't send this prompt
 * (2,140 characters)".
 */
export function withheldText(message: MessageOutput, content: Withheld): string {
  const length =
    content.length === null ? "" : ` (${formatValue(content.length, "count")} characters)`;
  return `${harnessName(content.harness)} didn't send this ${withheldNoun(message)}${length}`;
}

/**
 * Why `message`'s content isn't shown: withheld by its harness, or not stored yet; null when a
 * content row holds its blocks.
 */
export function contentNote(message: MessageOutput): string | null {
  const { content } = message;
  switch (content.kind) {
    case "blocks":
      return null;
    case "withheld":
      return withheldText(message, content);
    case "unstored":
      return "Content not stored yet";
    default: {
      const unknown: never = content;
      throw new Error(`cannot name message content ${JSON.stringify(unknown)}`);
    }
  }
}

/** The text a message's text blocks hold, joined; empty when it has none. */
export function messageText(blocks: readonly ContentBlockOutput[]): string {
  return blocks
    .flatMap((block) => (block.type === "text" ? [block.text] : []))
    .join("\n\n")
    .trim();
}

/** What opens a turn, as its rail tick and its Statistics row name it: its prompt, or why it's withheld. */
export function turnPrompt(turn: ConversationTurn): string | null {
  for (const entry of turn.entries) {
    if (entry.kind === "withheld" && entry.message.role === "user") {
      return withheldText(entry.message, entry.content);
    }
    if (entry.kind === "message" && entry.message.role === "user") {
      const text = messageText(entry.blocks);
      if (text !== "") return text;
    }
  }
  return null;
}

/** The text of the model's first reply in a turn, in full; null before it replies. */
export function turnReply(turn: ConversationTurn): string | null {
  for (const entry of turn.entries) {
    if (entry.kind === "message" && entry.message.role === "assistant") {
      const text = messageText(entry.blocks);
      if (text !== "") return text;
    }
  }
  return null;
}

/** The content row `message`'s blocks come from, whose secrets a reveal reads. */
export function messageSource(sessionId: string, message: BlocksMessage): RevealSource {
  return { sessionId, source: "message", id: message.id, revision: message.content.revision };
}

/**
 * The row a result's text, `content`, comes from: the tool call's stored result when the text is
 * that, else `holder`, the row of the message that holds the result.
 */
export function resultSource(
  content: Exclude<ToolResultContentOutput, { kind: "unstored" }>,
  holder: RevealSource,
): RevealSource {
  switch (content.kind) {
    case "inline":
      return holder;
    case "stored":
      return {
        sessionId: holder.sessionId,
        source: "tool_result",
        id: content.row_id,
        revision: content.revision,
      };
    default: {
      const unknown: never = content;
      throw new Error(`cannot reveal a result held as ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * The row of a part Claude Code stored in its request records, a message or the system prompt and
 * tools, whose secrets a reveal reads at `revision`.
 */
export function requestPartSource(
  sessionId: string,
  partId: string,
  revision: ContentRevisionOutput,
): RevealSource {
  return { sessionId, source: "request_part", id: partId, revision };
}

/** The row of a request's settings, whose secrets a reveal reads. */
export function requestSettingsSource(
  sessionId: string,
  settings: RequestSettingsOutput,
): RevealSource {
  return {
    sessionId,
    source: "request_settings",
    id: settings.attempt_id,
    revision: settings.revision,
  };
}
