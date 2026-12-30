import { displayTag } from "./display-tag";

/** A subagent type as shown in the UI, or “Unknown type” for a missing or blank tag. */
export function subagentTypeName(type: string | null): string {
  const tag = type?.trim() ?? "";
  if (tag === "") return "Unknown type";
  if (tag === "claude-code-guide") return "Claude Code guide";
  return displayTag(tag);
}
