import { HotkeysProvider, useHotkey } from "@tanstack/react-hotkeys";
import { cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { RAIL_HOTKEY, RAIL_HOTKEY_OPTIONS } from "./shortcuts";

afterEach(() => {
  cleanup();
  document.body.replaceChildren();
});

/** Registers the sidebar chord on `platform`, as the shell does, calling `onToggle`. */
function RailChord({ platform, onToggle }: { platform: "mac" | "linux"; onToggle: () => void }) {
  useHotkey(RAIL_HOTKEY, onToggle, { ...RAIL_HOTKEY_OPTIONS, platform });
  return null;
}

/** A text field, where a key is typing. */
function textField(): HTMLElement {
  const field = document.createElement("textarea");
  document.body.append(field);
  return field;
}

/** An element whose own handler takes the key first, as a code editor's keymap does. */
function handledKeyTarget(): HTMLElement {
  const editor = document.createElement("div");
  editor.addEventListener("keydown", (event) => event.preventDefault());
  document.body.append(editor);
  return editor;
}

test.each([
  {
    name: "Ctrl+B on the page",
    platform: "linux",
    target: () => document.body,
    isMeta: false,
    toggles: true,
  },
  {
    name: "Ctrl+B in a text field",
    platform: "linux",
    target: textField,
    isMeta: false,
    toggles: false,
  },
  {
    name: "Ctrl+B a handler took",
    platform: "linux",
    target: handledKeyTarget,
    isMeta: false,
    toggles: false,
  },
  {
    name: "Cmd+B on a Mac",
    platform: "mac",
    target: () => document.body,
    isMeta: true,
    toggles: true,
  },
  {
    name: "Cmd+B in a Mac text field",
    platform: "mac",
    target: textField,
    isMeta: true,
    toggles: false,
  },
  {
    name: "Ctrl+B on a Mac",
    platform: "mac",
    target: () => document.body,
    isMeta: false,
    toggles: false,
  },
] as const)("$name folds the sidebar: $toggles", ({ platform, target, isMeta, toggles }) => {
  const onToggle = vi.fn<() => void>();
  // Single-key shortcuts off, as the shell's provider turns every hotkey off by default then.
  render(
    <HotkeysProvider defaultOptions={{ hotkey: { enabled: false } }}>
      <RailChord platform={platform} onToggle={onToggle} />
    </HotkeysProvider>,
  );

  fireEvent.keyDown(target(), { key: "b", code: "KeyB", ctrlKey: !isMeta, metaKey: isMeta });

  expect(onToggle).toHaveBeenCalledTimes(toggles ? 1 : 0);
});
