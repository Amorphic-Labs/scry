import { subagentTypeName } from "#/lib/subagent-type";
import { ROW_KINDS } from "./tool-queries";
import type { RowKind } from "./tool-queries";

/**
 * What names one tool's page: the row's kind and the name its row shows, as the page's path
 * writes them (`builtin:Bash`). A built-in tool's name leaves its harness out, so a tool two
 * harnesses share has one page.
 */
export interface ToolRef {
  readonly kind: RowKind;
  readonly name: string;
}

/** The path segment of `ref`'s page. */
export function toolId(ref: ToolRef): string {
  return `${ref.kind}:${ref.name}`;
}

/** The tool `id` names, or null when its kind is none of the kinds or it names nothing. */
export function parseToolId(id: string): ToolRef | null {
  const separator = id.indexOf(":");
  if (separator === -1) return null;
  const name = id.slice(separator + 1);
  const kind = ROW_KINDS.find((candidate) => candidate === id.slice(0, separator));
  return kind === undefined || name === "" ? null : { kind, name };
}

/** The name in the page title and breadcrumb. The path always carries the original id. */
export function toolDisplayName(ref: ToolRef): string {
  return ref.kind === "subagent" ? subagentTypeName(ref.name) : ref.name;
}
