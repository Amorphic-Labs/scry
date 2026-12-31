import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { Compartment, EditorState } from "@codemirror/state";
import type { Extension } from "@codemirror/state";
import { EditorView, keymap, lineNumbers } from "@codemirror/view";
import { useDescribeSchema } from "@scry/api/endpoints/monitors/monitors";
import type { SqlTableOutput } from "@scry/api/model";
import { useEffect, useEffectEvent, useId, useImperativeHandle, useRef } from "react";
import type { Ref } from "react";
import { FieldError } from "#/components/ui/field";
import { RUN_HOTKEY } from "#/lib/shortcuts";
import { clickhouseSql } from "./clickhouse";
import { sqlEditorTheme } from "./theme";

const NO_TABLES: readonly SqlTableOutput[] = [];

/** Where the language sits in the editor, so the tables arriving later change it in place. */
const languageSlot = new Compartment();

/** Where the editor's attributes for assistive technology sit, so an error changes them in place. */
const attributesSlot = new Compartment();

/** What the editing area tells assistive technology: its name, whether it is read-only, and its error. */
function contentAttributes(label: string, isReadOnly: boolean, errorId: string | null): Extension {
  return EditorView.contentAttributes.of({
    "aria-label": label,
    "aria-readonly": String(isReadOnly),
    // An editable area takes focus without it, but axe looks for it in a box that scrolls.
    tabindex: "0",
    ...(errorId === null ? {} : { "aria-describedby": errorId, "aria-invalid": "true" }),
  });
}

/** Inserts at the current selection, preserving editor history and returning keyboard focus. */
export interface SqlEditorHandle {
  insert: (text: string) => void;
}

interface SqlEditorProps {
  editorRef?: Ref<SqlEditorHandle>;
  value: string;
  onChange: (value: string) => void;
  /** Runs the query: `RUN_HOTKEY` in the editor. */
  onRun: () => void;
  /** Whether the text can't be changed; it can still be selected and copied. */
  isReadOnly: boolean;
  /** What the editor is called to a screen reader. */
  label: string;
  /** The message to show under the editor, such as ClickHouse's refusal; null for none. */
  error: string | null;
}

/**
 * A ClickHouse SQL editor (CodeMirror 6), full width with hairlines above and below: keywords,
 * functions and types, `{name:Type}` placeholders marked, and completion of the records views and
 * their columns from `GET /schema`, each column with its type and description. It edits `value`,
 * which the caller owns, and runs the query on `RUN_HOTKEY`.
 */
export function SqlEditor({
  value,
  onChange,
  onRun,
  isReadOnly,
  label,
  error,
  editorRef,
}: SqlEditorProps) {
  const host = useRef<HTMLDivElement>(null);
  const editor = useRef<EditorView | null>(null);
  const schema = useDescribeSchema();
  const tables = schema.data?.data.tables ?? NO_TABLES;
  const errorId = useId();
  const describedBy = error === null ? null : errorId;
  useImperativeHandle(
    editorRef,
    () => ({
      insert(text) {
        const view = editor.current;
        if (view === null || isReadOnly) return;
        view.focus();
        view.dispatch(view.state.replaceSelection(text), { scrollIntoView: true });
      },
    }),
    [isReadOnly],
  );

  // The editor keeps its own undo history and cursor, so the effect that makes it reads the text
  // and the callbacks as they are then; `value` and `tables` below push a change in.
  const textNow = useEffectEvent(() => value);
  const tablesNow = useEffectEvent(() => tables);
  const attributesNow = useEffectEvent(() => contentAttributes(label, isReadOnly, describedBy));
  const reportChange = useEffectEvent(onChange);
  const run = useEffectEvent(onRun);
  useEffect(() => {
    if (host.current === null) return undefined;
    const view = new EditorView({
      parent: host.current,
      state: EditorState.create({
        doc: textNow(),
        extensions: [
          history(),
          lineNumbers(),
          // A long line wraps instead of running off the edge, where a phone can't scroll to read it.
          EditorView.lineWrapping,
          keymap.of([
            {
              // CodeMirror spells a chord's keys with `-`.
              key: RUN_HOTKEY.replaceAll("+", "-"),
              run: () => {
                run();
                return true;
              },
            },
            ...defaultKeymap,
            ...historyKeymap,
          ]),
          languageSlot.of(clickhouseSql(tablesNow())),
          sqlEditorTheme,
          EditorState.readOnly.of(isReadOnly),
          attributesSlot.of(attributesNow()),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) reportChange(update.state.doc.toString());
          }),
        ],
      }),
    });
    editor.current = view;
    return () => {
      editor.current = null;
      view.destroy();
    };
  }, [isReadOnly]);

  useEffect(() => {
    editor.current?.dispatch({ effects: languageSlot.reconfigure(clickhouseSql(tables)) });
  }, [tables]);

  // An error names itself to a screen reader without a rebuild, which would drop the cursor and
  // the undo history.
  useEffect(() => {
    editor.current?.dispatch({
      effects: attributesSlot.reconfigure(contentAttributes(label, isReadOnly, describedBy)),
    });
  }, [label, isReadOnly, describedBy]);

  useEffect(() => {
    const view = editor.current;
    if (view !== null && view.state.doc.toString() !== value) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: value } });
    }
  }, [value]);

  return (
    <div className="flex flex-col gap-1.5">
      <div ref={host} className="border-b border-line" />
      {error !== null && (
        <div className="px-5">
          <FieldError id={errorId}>{error}</FieldError>
        </div>
      )}
      {schema.status === "error" && (
        <p className="px-5 text-xs text-muted-foreground">
          Table and column names aren&apos;t offered: the scry API didn&apos;t answer the schema
          read.
        </p>
      )}
    </div>
  );
}
