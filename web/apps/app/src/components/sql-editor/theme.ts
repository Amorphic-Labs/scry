import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import type { Extension } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { tags } from "@lezer/highlight";

// web/DESIGN.md: greyscale, where colour means data and the accent is for the primary action, so
// syntax takes weight and grey steps, and a `{name:Type}` placeholder takes weight on a grey chip.
// Every colour is a token of styles.css, which the light and dark themes each set, so one theme
// serves both.
const editorTheme = EditorView.theme({
  "&": {
    color: "var(--foreground)",
    backgroundColor: "var(--card)",
    fontSize: "12px",
    maxHeight: "40dvh",
  },
  "&.cm-focused": { outline: "2px solid var(--primary)", outlineOffset: "-2px" },
  ".cm-scroller": { fontFamily: "var(--font-mono)", lineHeight: "20px", padding: "10px 0" },
  ".cm-content": { minHeight: "80px", padding: "0", caretColor: "var(--foreground)" },
  ".cm-gutters": { backgroundColor: "var(--card)", color: "var(--fg-3)", border: "none" },
  // The line numbers start on the cards' 20px edge and end 6px before the code, in a gutter at least 48px wide.
  ".cm-lineNumbers .cm-gutterElement": {
    boxSizing: "border-box",
    minWidth: "48px",
    padding: "0 6px 0 20px",
    fontVariantNumeric: "tabular-nums",
  },
  ".cm-line": { padding: "0 20px 0 6px" },
  ".cm-cursor": { borderLeftColor: "var(--foreground)" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground":
    { backgroundColor: "var(--primary-tint)" },
  ".cm-sql-parameter": {
    color: "var(--foreground)",
    fontWeight: "600",
    backgroundColor: "var(--bg-3)",
    borderRadius: "4px",
  },
  ".cm-tooltip": {
    border: "none",
    borderRadius: "var(--radius-lg)",
    backgroundColor: "var(--popover)",
    color: "var(--foreground)",
    boxShadow: "var(--elevation)",
    overflow: "hidden",
  },
  ".cm-tooltip.cm-tooltip-autocomplete > ul": { fontFamily: "var(--font-mono)" },
  ".cm-tooltip-autocomplete ul li": { padding: "2px 12px" },
  ".cm-tooltip-autocomplete ul li[aria-selected]": {
    backgroundColor: "var(--pop-hover)",
    color: "var(--foreground)",
  },
  ".cm-completionDetail": {
    color: "var(--muted-foreground)",
    fontStyle: "normal",
    marginLeft: "12px",
  },
  ".cm-completionInfo": {
    padding: "8px 12px",
    fontFamily: "var(--font-sans)",
    color: "var(--fg-1)",
    maxWidth: "20rem",
  },
});

const highlighting = HighlightStyle.define([
  { tag: tags.keyword, color: "var(--foreground)", fontWeight: "600" },
  { tag: [tags.standard(tags.name), tags.typeName], color: "var(--fg-1)" },
  { tag: [tags.string, tags.special(tags.string)], color: "var(--muted-foreground)" },
  { tag: [tags.number, tags.bool, tags.null], color: "var(--foreground)" },
  { tag: tags.comment, color: "var(--muted-foreground)", fontStyle: "italic" },
  { tag: [tags.operator, tags.punctuation, tags.paren, tags.brace], color: "var(--fg-1)" },
]);

/** The editor's look: scry's tokens for the frame, the popups and the syntax. */
export const sqlEditorTheme: Extension = [editorTheme, syntaxHighlighting(highlighting)];
