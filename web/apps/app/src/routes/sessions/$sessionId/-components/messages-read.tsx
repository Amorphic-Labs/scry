import type { ComponentProps } from "react";
import { ReadFailure } from "./read-failure";
import type { SessionConversation } from "./session-conversation";

interface MessagesReadProps {
  messages: ComponentProps<typeof SessionConversation>["messages"];
  /** What the panel reads from the messages, in lower case, such as "tool content". */
  subject: string;
}

/**
 * The read state of the message pages `subject` comes from: loading, failed with a retry, or
 * still reading later pages; nothing once every page is read.
 */
export function MessagesRead({ messages, subject }: MessagesReadProps) {
  const subjectAtStart = `${subject.charAt(0).toUpperCase()}${subject.slice(1)}`;
  switch (messages.status) {
    case "pending":
      return <output className="block px-5 py-3 text-xs">Loading {subject}…</output>;
    case "error":
      return (
        <ReadFailure
          subject={subjectAtStart}
          isPartial={messages.data !== undefined}
          onRetry={() => {
            // Query keeps any retry failure visible in this same content alert.
            void messages.refetch();
          }}
        />
      );
    case "success":
      return messages.hasNextPage ? (
        <output className="block px-5 py-3 text-xs">
          Loading more messages; {subject} may be incomplete.
        </output>
      ) : null;
    default: {
      const unknown: never = messages;
      throw new Error(`cannot show the read of ${subject} ${JSON.stringify(unknown)}`);
    }
  }
}
