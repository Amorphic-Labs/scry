import type { ReactNode } from "react";

interface SessionNameProps {
  /** Whether the name is the first line a person typed into the session, which has no title. */
  isPrompt: boolean;
  children: ReactNode;
}

/** A session's name, muted when it is its first prompt's line, so it doesn't read as a title. */
export function SessionName({ isPrompt, children }: SessionNameProps) {
  return isPrompt ? <span className="muted-to-ellipsis">{children}</span> : children;
}
