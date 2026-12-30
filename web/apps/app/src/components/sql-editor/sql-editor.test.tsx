import { CompletionContext } from "@codemirror/autocomplete";
import type { Completion, CompletionSource } from "@codemirror/autocomplete";
import { deleteCharBackward, undo } from "@codemirror/commands";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { getDescribeSchemaUrl } from "@scry/api/endpoints/monitors/monitors";
import { getDescribeSchemaMockHandler } from "@scry/api/endpoints/monitors/monitors.msw";
import type { SqlSchema } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { createRef } from "react";
import type { ComponentProps } from "react";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { clickhouseSql } from "./clickhouse";
import { SqlEditor } from "./sql-editor";
import type { SqlEditorHandle } from "./sql-editor";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

const SCHEMA: SqlSchema = {
  tables: [
    {
      name: "records_tool_calls",
      engine: "View",
      sorting_key: "",
      comment: "One row per tool call.",
      columns: [
        { name: "tool", type: "LowCardinality(String)", comment: "The tool's name." },
        { name: "duration_ms", type: "UInt64" },
      ],
    },
    {
      name: "records_sessions",
      engine: "View",
      sorting_key: "",
      columns: [{ name: "session_id", type: "String", comment: "The session's id." }],
    },
  ],
};

/** The completions `state` offers at its cursor, whichever source. */
async function offeredIn(state: EditorState): Promise<Completion[]> {
  const cursor = state.selection.main.head;
  const context = new CompletionContext(state, cursor, true);
  const sources = state.languageDataAt<CompletionSource>("autocomplete", cursor);
  const results = await Promise.all(sources.map(async (source) => source(context)));
  return results.flatMap((result) => result?.options ?? []);
}

/** The completions the editor offers for `text` with the cursor at `cursor`, whichever source. */
async function offeredAt(text: string, cursor: number): Promise<Completion[]> {
  return offeredIn(
    EditorState.create({
      doc: text,
      selection: { anchor: cursor },
      extensions: [clickhouseSql(SCHEMA.tables)],
    }),
  );
}

type EditorProps = ComponentProps<typeof SqlEditor>;

/** `client`'s provider around an editor, so a rerender of it keeps the schema the editor read. */
function editor(client: QueryClient, props: Partial<EditorProps>) {
  return (
    <QueryClientProvider client={client}>
      <SqlEditor
        value="SELECT 1"
        onChange={() => undefined}
        onRun={() => undefined}
        isReadOnly={false}
        label="Monitor SQL"
        error={null}
        {...props}
      />
    </QueryClientProvider>
  );
}

test("shows the text under its label and reports an edit", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  server.use(getDescribeSchemaMockHandler(SCHEMA));
  const onChange = vi.fn();
  render(editor(client, { onChange }));
  const textbox = await screen.findByRole("textbox", { name: "Monitor SQL" });
  expect(textbox.textContent).toBe("SELECT 1");

  EditorView.findFromDOM(textbox)?.dispatch({ changes: { from: 8, insert: " + 1" } });
  expect(onChange).toHaveBeenCalledExactlyOnceWith("SELECT 1 + 1");
});

test("takes a text its owner changes", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  server.use(getDescribeSchemaMockHandler(SCHEMA));
  const { rerender } = render(editor(client, {}));
  const textbox = await screen.findByRole("textbox", { name: "Monitor SQL" });
  rerender(editor(client, { value: "SELECT 2" }));
  await waitFor(() => {
    expect(textbox.textContent).toBe("SELECT 2");
  });
});

test("inserting a column replaces the current selection, focuses the editor and can be undone", async () => {
  // Browsers queue selectionchange; happy-dom dispatches it during CodeMirror's DOM update.
  const dispatch = document.dispatchEvent.bind(document);
  const selectionEvents = vi.spyOn(document, "dispatchEvent").mockImplementation((event) => {
    if (event.type !== "selectionchange") return dispatch(event);
    queueMicrotask(() => dispatch(event));
    return true;
  });
  server.use(getDescribeSchemaMockHandler(SCHEMA));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const editorRef = createRef<SqlEditorHandle>();
  const onChange = vi.fn();
  render(editor(client, { editorRef, onChange }));
  const textbox = await screen.findByRole("textbox", { name: "Monitor SQL" });
  const view = EditorView.findFromDOM(textbox);
  if (view === null) throw new Error("the visible SQL field has an editor");
  view.dispatch({ selection: { anchor: 7, head: 8 } });
  editorRef.current?.insert("`duration_ms`");
  expect(textbox.textContent).toBe("SELECT `duration_ms`");
  expect(document.activeElement).toBe(textbox);
  expect(onChange).toHaveBeenLastCalledWith("SELECT `duration_ms`");
  undo(view);
  expect(textbox.textContent).toBe("SELECT 1");
  await Promise.resolve();
  selectionEvents.mockRestore();
});

test("shows an error under the editor", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  server.use(getDescribeSchemaMockHandler(SCHEMA));
  render(editor(client, { error: "Syntax error at position 8" }));
  expect((await screen.findByRole("alert")).textContent).toBe("Syntax error at position 8");
});

test("describes the editor by its error to a screen reader, without rebuilding it", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  server.use(getDescribeSchemaMockHandler(SCHEMA));
  const { rerender } = render(editor(client, {}));
  const textbox = await screen.findByRole("textbox", { name: "Monitor SQL" });
  expect(textbox.getAttribute("aria-invalid")).toBeNull();

  rerender(editor(client, { error: "Syntax error at position 8" }));
  const described = await screen.findByRole("textbox", {
    name: "Monitor SQL",
    description: "Syntax error at position 8",
  });
  expect(described.getAttribute("aria-invalid")).toBe("true");
  // The same editing area: a rebuild would drop the cursor and the undo history.
  expect(described).toBe(textbox);

  rerender(editor(client, {}));
  await waitFor(() => {
    expect(textbox.getAttribute("aria-describedby")).toBeNull();
  });
});

test("wraps a long line instead of running it off the edge", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  server.use(getDescribeSchemaMockHandler(SCHEMA));
  render(editor(client, {}));
  expect((await screen.findByRole("textbox", { name: "Monitor SQL" })).classList).toContain(
    "cm-lineWrapping",
  );
});

test("a read-only editor says so and refuses an edit", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  server.use(getDescribeSchemaMockHandler(SCHEMA));
  const onChange = vi.fn();
  render(editor(client, { isReadOnly: true, onChange }));
  const textbox = await screen.findByRole("textbox", { name: "Monitor SQL" });
  expect(textbox.getAttribute("aria-readonly")).toBe("true");
  const view = EditorView.findFromDOM(textbox);
  if (view === null) throw new Error("the editor has no view");
  // The way a person edits: a command at the cursor, which a read-only state refuses.
  view.dispatch({ selection: { anchor: 8 } });
  expect(deleteCharBackward(view)).toBe(false);
  expect(view.state.doc.toString()).toBe("SELECT 1");
  expect(onChange).not.toHaveBeenCalled();
});

test("offers the tables the schema read brings, in the editor it rendered", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  server.use(getDescribeSchemaMockHandler(SCHEMA));
  render(editor(client, { value: "SELECT * FROM records_" }));
  const view = EditorView.findFromDOM(await screen.findByRole("textbox", { name: "Monitor SQL" }));
  if (view === null) throw new Error("the editor has no view");
  view.dispatch({ selection: { anchor: view.state.doc.length } });
  await waitFor(async () => {
    expect((await offeredIn(view.state)).map(({ label }) => label)).toContain("records_tool_calls");
  });
});

test("says table and column names aren't offered when the schema read fails", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  server.use(http.get(`*${getDescribeSchemaUrl()}`, () => new HttpResponse(null, { status: 500 })));
  render(editor(client, {}));
  expect(await screen.findByText(/Table and column names aren't offered/u)).toBeTruthy();
});

test("offers the tables, and a table's columns with their types and descriptions", async () => {
  const tables = await offeredAt("SELECT * FROM records_", 22);
  expect(tables.map(({ label }) => label)).toStrictEqual(
    expect.arrayContaining(["records_tool_calls", "records_sessions"]),
  );

  const qualified = await offeredAt("SELECT records_tool_calls.", 26);
  expect(qualified).toStrictEqual([
    expect.objectContaining({
      label: "tool",
      detail: "LowCardinality(String)",
      info: "The tool's name.",
    }),
    expect.objectContaining({ label: "duration_ms", detail: "UInt64" }),
  ]);
});

test("offers the columns of the tables the statement reads, before its FROM", async () => {
  const text = "SELECT too FROM records_tool_calls";
  const offered = await offeredAt(text, "SELECT too".length);
  const labels = offered.map(({ label }) => label);
  expect(labels).toContain("duration_ms");
  expect(labels).not.toContain("session_id");
});

test("spells a function as ClickHouse does, not in lowercase", async () => {
  const offered = await offeredAt("SELECT uniqEx", "SELECT uniqEx".length);
  expect(offered.map(({ label }) => label)).toContain("uniqExact");
});

test("marks a placeholder ClickHouse substitutes, and none in a string or a comment", async () => {
  server.use(getDescribeSchemaMockHandler(SCHEMA));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    editor(client, {
      value: "SELECT '{tool:String}' AS label, {least:UInt32} AS n -- {note:String}",
    }),
  );
  const textbox = await screen.findByRole("textbox", { name: "Monitor SQL" });
  const marked = [...textbox.querySelectorAll(".cm-sql-parameter")].map(
    ({ textContent }) => textContent,
  );
  expect(marked).toEqual(["{least:UInt32}"]);
});
