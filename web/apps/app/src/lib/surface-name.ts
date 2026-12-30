import { displayTag } from "./display-tag";

const SURFACE_NAMES = new Map([
  ["cli", "CLI"],
  ["cursor", "Cursor"],
  ["desktop", "Desktop"],
  ["exec", "Exec"],
  ["web", "Web"],
  ["t3-code", "T3 Code"],
  ["vs-code", "VS Code"],
  ["claude-vscode", "Claude VS Code"],
  ["claude-desktop", "Claude Desktop"],
  ["codex-cli-rs", "Codex CLI"],
  ["codex-tui", "Codex TUI"],
  ["codex-vscode", "Codex VS Code"],
  ["sdk-cli", "SDK CLI"],
  ["sdk-ts", "SDK TS"],
  ["sdk-py", "SDK Python"],
  // Explicitly recorded categories, distinct from missing and folded rows.
  ["unknown", "Unknown"],
  ["other", "Other"],
]);

const SURFACE_ALIASES = new Map([
  ["t3code", "t3-code"],
  ["vscode", "vs-code"],
]);
const BUILTIN_NAMES = new Set(SURFACE_NAMES.values());

/** Known aliases share one ID and tag. Custom launchers keep their original spelling. */
export function surfaceIdentity(surface: string | null): { id: string; name: string; tag: string } {
  const tag = surface?.trim() ?? "";
  const normalized = tag.toLowerCase().replaceAll(/[_ ]/gu, "-");
  const key = SURFACE_ALIASES.get(normalized) ?? normalized;
  const known = SURFACE_NAMES.get(key);
  if (known !== undefined) return { id: known, name: known, tag: key };
  // Reserve built-in IDs even when their launcher is absent.
  const id = BUILTIN_NAMES.has(tag) || tag.startsWith("\u0000") ? `\u0000raw:${tag}` : tag;
  return { id, name: displayTag(tag) || "Unknown", tag };
}

/** The application that started a session, or “Unknown” for a missing or blank entry point. */
export function surfaceName(surface: string | null): string {
  return surfaceIdentity(surface).name;
}
