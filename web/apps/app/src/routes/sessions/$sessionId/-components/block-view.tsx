import type { ContentBlockOutput } from "@scry/api/model";
import { cn } from "cn";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import ImageIcon from "lucide-react/icons/image";
import { CodeBlock } from "#/components/ui/code-block";
import { SecretText } from "#/components/tool-content/secret-text";
import type { RevealSource } from "#/components/tool-content/secret-text";
import { Disclosure } from "./disclosure";
import { MarkdownText } from "./markdown-text";

/**
 * How a message's text reads: a person's prompt, a prompt the harness wrote, a model's reply,
 * formatted from its Markdown, or anything else. All but a reply read exactly as written.
 */
export type TextTone = "prompt" | "harness" | "reply" | "other";

interface BlockViewProps {
  block: ContentBlockOutput;
  tone: TextTone;
  /** The content row that holds `block`, whose secrets a reveal reads. */
  source: RevealSource;
  /** Opens a reply's code with its lines wrapped, for a narrow column such as a side panel. */
  isWrappedAtFirst?: boolean;
}

/**
 * One block of a message as the conversation draws it: text, thinking, an image or a block of
 * another type. It draws nothing for a `tool_use` or `tool_result` block, which a caller draws
 * itself.
 */
export function BlockView({ block, tone, source, isWrappedAtFirst = false }: BlockViewProps) {
  switch (block.type) {
    case "text":
      return tone === "reply" ? (
        <MarkdownText text={block.text} source={source} isWrappedAtFirst={isWrappedAtFirst} />
      ) : (
        <p
          className={cn(
            "max-w-reading-measure text-sm/5 wrap-break-word whitespace-pre-wrap",
            tone === "prompt" && "font-medium",
            tone === "harness" && "text-muted-foreground",
          )}
        >
          <SecretText text={block.text} source={source} />
        </p>
      );
    case "thinking":
      return (
        <details className="group/thinking text-xs text-muted-foreground">
          <summary className="flex h-5 cursor-default items-center gap-1.5">
            <ChevronRightIcon
              aria-hidden="true"
              className="size-3.5 transition-transform group-open/thinking:rotate-90"
            />
            Thinking
          </summary>
          {/* Under the summary's label, one 6px step below it. */}
          <p className="mt-1.5 max-w-reading-measure pl-5 text-xs/5 wrap-break-word whitespace-pre-wrap italic">
            {block.text === null ? (
              "The provider redacted this reasoning."
            ) : (
              <SecretText text={block.text} source={source} />
            )}
          </p>
        </details>
      );
    case "image":
      return (
        <p className="flex h-5 items-center gap-1.5 text-xs text-muted-foreground">
          <ImageIcon aria-hidden="true" className="size-3.5" />
          Image{block.media_type === null ? "" : `, ${block.media_type}`}
        </p>
      );
    case "other":
      return (
        <Disclosure
          className="text-xs text-muted-foreground"
          summary={
            <summary className="flex h-5 cursor-default items-center">
              A {block.block_type} block
            </summary>
          }
        >
          <CodeBlock code={block.raw} />
        </Disclosure>
      );
    case "tool_use":
    case "tool_result":
      // The conversation draws calls and results as their own entries, never inside a message.
      return null;
    default: {
      const unknown: never = block;
      throw new Error(`cannot draw content block ${JSON.stringify(unknown)}`);
    }
  }
}
