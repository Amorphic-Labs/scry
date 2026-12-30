import type { Hotkey, LetterKey } from "@tanstack/react-hotkeys";
import type { Feature } from "./slots";
import type { FileRouteTypes } from "#/routeTree.gen";

/** A page the palette and the `G` shortcuts go to. */
export interface Destination {
  readonly label: string;
  readonly to: FileRouteTypes["to"];
  /** `G` then a letter; null when every letter of the label is already taken. */
  readonly hotkey: readonly ["G", LetterKey] | null;
}

/** One shortcut, as the shell registers it and the shortcuts sheet lists it. */
export interface Shortcut {
  readonly name: string;
  readonly hotkey: Hotkey;
  readonly run: () => void;
}

/** The chord that opens the command palette. */
export const PALETTE_HOTKEY = "Mod+K" satisfies Hotkey;
/** The chord that runs the query in a SQL editor. */
export const RUN_HOTKEY = "Mod+Enter" satisfies Hotkey;
/** The key that opens the shortcuts sheet. */
export const SHORTCUTS_HOTKEY = "?" satisfies Hotkey;
/** The chord that folds or opens the sidebar: Ctrl+B, or Cmd+B on a Mac. */
export const RAIL_HOTKEY = "Mod+B" satisfies Hotkey;
/**
 * The sidebar chord's options: on while single-key shortcuts are off, as a chord, and leaving the
 * key to a focused text field or editor and to a handler that took it first.
 */
export const RAIL_HOTKEY_OPTIONS = {
  enabled: true,
  ignoreInputs: true,
  ignoreDefaultPrevented: true,
} as const;

/** A one-chord `hotkey` as `aria-keyshortcuts` lists it, its `Mod` spelled out for each platform's key. */
export function ariaKeyShortcuts(hotkey: string): string {
  return hotkey.includes("Mod")
    ? ["Meta", "Control"].map((key) => hotkey.replace("Mod", key)).join(" ")
    : hotkey;
}

function isLetterKey(character: string): character is LetterKey {
  return /^[A-Z]$/.test(character);
}

/**
 * The pages whose `G` letter is fixed instead of their label's first free one: Query's, and System
 * health's, which keeps the pipeline page's letter; no other page takes them.
 */
const FIXED_LETTERS: Readonly<Partial<Record<FileRouteTypes["to"], LetterKey>>> = {
  "/query": "Y",
  "/settings/pipeline": "P",
};

/**
 * Home (`G H`), Settings (`G S`), then every feature's nav items in the order `features` lists
 * them, each taking the first unused label letter, except the fixed letters; then the settings
 * pages, which only a fixed letter gives a shortcut.
 */
export function destinations(features: readonly Feature[]): Destination[] {
  const taken = new Set<LetterKey>(["H", "S", ...Object.values(FIXED_LETTERS)]);
  const found: Destination[] = [
    { label: "Home", to: "/", hotkey: ["G", "H"] },
    { label: "Settings", to: "/settings", hotkey: ["G", "S"] },
  ];
  for (const { label, to } of features.flatMap((feature) => feature.nav ?? [])) {
    // `match` returns null for a label without letters.
    const letters: readonly string[] = label.toUpperCase().match(/[A-Z]/g) ?? [];
    const letter = FIXED_LETTERS[to] ?? letters.filter(isLetterKey).find((key) => !taken.has(key));
    if (letter !== undefined) taken.add(letter);
    found.push({ label, to, hotkey: letter === undefined ? null : ["G", letter] });
  }
  for (const { label, to } of features.flatMap((feature) => feature.settingsPages ?? [])) {
    const letter = FIXED_LETTERS[to];
    found.push({ label, to, hotkey: letter === undefined ? null : ["G", letter] });
  }
  return found;
}
