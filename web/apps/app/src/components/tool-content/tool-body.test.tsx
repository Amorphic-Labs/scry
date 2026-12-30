import { QueryClient, QueryClientProvider, focusManager } from "@tanstack/react-query";
import {
  createRootRoute,
  createRoute,
  createRouter,
  createMemoryHistory,
  RouterProvider,
} from "@tanstack/react-router";
import type { ReactNode } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { getRevealSecretsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { ToolBody } from "./tool-body";
import { BASH, CONTENT_REVISION } from "#/routes/sessions/$sessionId/-components/session-fixtures";

const server = setupServer();
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.restoreAllMocks();
});
afterAll(() => server.close());

test("an explicit content source reveals outside the Session route and remasks on selection", async () => {
  const requests: string[] = [];
  server.use(
    http.get("*/api/v0/sessions/:session/secrets/:source/:id", ({ request }) => {
      requests.push(request.url);
      return HttpResponse.json({ secrets: ["synthetic-revealed-value"] });
    }),
  );
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const body = (sessionId: string, id: string) => (
    <QueryClientProvider client={client}>
      <ToolBody
        tool={BASH}
        kind="input"
        code={'{"command":"echo [secret:test:0]"}'}
        source={{ sessionId, source: "message", id, revision: CONTENT_REVISION }}
      />
    </QueryClientProvider>
  );
  const view = render(body("first-session", "first-message"));
  expect(requests).toHaveLength(0);
  fireEvent.click(screen.getByRole("button", { name: /Reveal 1 secret/ }));
  await waitFor(() => expect(screen.getByText(/echo synthetic-revealed-value/)).toBeDefined());
  expect(requests[0]).toContain("/sessions/first-session/secrets/message/first-message");
  view.rerender(body("second-session", "second-message"));
  expect(screen.queryByText(/echo synthetic-revealed-value/)).toBeNull();
  expect(requests).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: /Reveal 1 secret/ }));
  await waitFor(() => expect(requests).toHaveLength(2));
  expect(requests[1]).toContain("/sessions/second-session/secrets/message/second-message");
});

test("a reveal reads once per click: no refocus or refresh reads it again, and no cache keeps it", async () => {
  const requests: string[] = [];
  server.use(
    getRevealSecretsMockHandler(({ request }) => {
      requests.push(request.url);
      return { secrets: ["synthetic-revealed-value"] };
    }),
  );
  // Stale at once, as the app's reads are 30 s after they land, so a refocus would read a query again.
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 0 } } });
  const view = render(
    <QueryClientProvider client={client}>
      <ToolBody
        tool={BASH}
        kind="input"
        code={'{"command":"echo [secret:test:0]"}'}
        source={{
          sessionId: "synthetic-session",
          source: "message",
          id: "synthetic-input",
          revision: CONTENT_REVISION,
        }}
      />
    </QueryClientProvider>,
  );
  fireEvent.click(screen.getByRole("button", { name: /Reveal 1 secret/ }));
  await screen.findByText(/echo synthetic-revealed-value/);
  act(() => {
    focusManager.setFocused(false);
    focusManager.setFocused(true);
  });
  await waitFor(() => expect(client.isFetching()).toBe(0));
  expect(requests).toHaveLength(1);
  // The top bar's refresh.
  await act(() => client.invalidateQueries());
  expect(requests).toHaveLength(1);
  expect(new URL(requests[0] ?? "").searchParams.get("content_hash")).toBe(
    CONTENT_REVISION.content_hash,
  );
  expect(client.getQueryCache().getAll()).toHaveLength(0);
  view.unmount();
  await waitFor(() => expect(client.getMutationCache().getAll()).toHaveLength(0));
});

function inputBody(category: typeof BASH.category, code: string) {
  return (
    <ToolBody
      tool={{ ...BASH, category }}
      kind="input"
      code={code}
      source={{
        sessionId: "synthetic-session",
        source: "message",
        id: "synthetic-input",
        revision: CONTENT_REVISION,
      }}
    />
  );
}

test("a guarded tool-input reveal preserves UInt64 identity and stays masked on conflict", async () => {
  const requests: URL[] = [];
  server.use(
    http.get("*/api/v0/sessions/:session/secrets/tool_input/:id", ({ request }) => {
      requests.push(new URL(request.url));
      return HttpResponse.json(
        {
          type: "/problems/conflict",
          title: "Conflict",
          status: 409,
          detail: "Content revision changed",
        },
        { status: 409 },
      );
    }),
  );
  render(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <ToolBody
        tool={BASH}
        kind="input"
        code={'{"command":"echo [secret:test:0]"}'}
        source={{
          sessionId: "guard-session",
          source: "tool_input",
          id: "guard-call",
          revision: { normalizer_version: 2, content_hash: "18446744073709551615" },
        }}
      />
    </QueryClientProvider>,
  );
  expect(requests).toHaveLength(0);
  fireEvent.click(screen.getByRole("button", { name: /Reveal 1 secret/ }));
  await screen.findByText("can't reveal");
  expect(requests).toHaveLength(1);
  expect(requests[0]?.pathname).toBe(
    "/api/v0/sessions/guard-session/secrets/tool_input/guard-call",
  );
  expect(requests[0]?.searchParams.get("normalizer_version")).toBe("2");
  expect(requests[0]?.searchParams.get("content_hash")).toBe("18446744073709551615");
  expect(screen.getByText(/echo \[secret:test:0\]/)).toBeDefined();
});

function renderWithSource(body: ReactNode) {
  const root = createRootRoute();
  const route = createRoute({
    getParentRoute: () => root,
    path: "/sessions/$sessionId/",
    component: () => body,
  });
  const router = createRouter({
    routeTree: root.addChildren([route]),
    history: createMemoryHistory({ initialEntries: ["/sessions/synthetic-session/"] }),
  });
  return render(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
}

test.each([
  ["", "new text"],
  ["old text", ""],
  ["", ""],
  ["same", "same"],
])("requested replacements preserve empty and identical strings (%s, %s)", (before, after) => {
  render(
    inputBody(
      "file_edit",
      JSON.stringify({ old_string: before, new_string: after, extra: "retained" }),
    ),
  );
  expect(screen.getByText("Requested change")).toBeDefined();
  expect(screen.getByText("Removed text")).toBeDefined();
  expect(screen.getByText("Inserted text")).toBeDefined();
  expect(screen.getByText(/"extra": "retained"/u)).toBeDefined();
  expect(screen.queryByText("No text change requested") !== null).toBe(before === after);
});

test.each(["patch", "input", "raw"])(
  "supplied %s preserves file and hunk control lines",
  (field) => {
    const patch =
      "*** Begin Patch\n*** Delete File: old.ts\n*** Update File: new.ts\n@@\n-before\n+after\n*** End Patch";
    render(inputBody("file_edit", field === "raw" ? patch : JSON.stringify({ [field]: patch })));
    expect(screen.getByText("Requested change")).toBeDefined();
    expect(screen.getAllByRole("region", { name: "Code" })[0]?.textContent).toBe(patch);
  },
);

test.each([
  { category: "plan", input: { plan: [{ step: "Future", status: "unknown" }] } },
  { category: "plan", input: { plan: [{ step: 1, status: "pending" }] } },
  { category: "file_edit", input: { old_string: 3, new_string: "x" } },
  { category: "file_read", input: { path: "x", offset: "zero" } },
  { category: "code_search", input: { pattern: ["x"] } },
  { category: "other", input: { plan: [{ step: "No category inference", status: "pending" }] } },
] as const)("unsupported $category bodies keep the complete source", ({ category, input }) => {
  render(inputBody(category, JSON.stringify(input)));
  expect(screen.queryByText("Submitted plan")).toBeNull();
  expect(screen.queryByText("Requested change")).toBeNull();
  expect(screen.getByRole("region", { name: "Code" }).textContent).toBe(
    JSON.stringify(input, null, 2),
  );
});

test("Read preserves a zero offset and search keeps exact output without match counts", () => {
  render(
    <>
      {inputBody("file_read", '{"path":"demo.ts","offset":0,"limit":0}')}
      <ToolBody
        tool={{ ...BASH, category: "code_search" }}
        kind="result"
        code={'2\n<script>alert("synthetic")</script>'}
        source={{
          sessionId: "synthetic-session",
          source: "message",
          id: "synthetic-output",
          revision: CONTENT_REVISION,
        }}
      />
    </>,
  );
  expect(
    screen.getByText(
      (_, node) => node?.tagName === "CODE" && node.textContent === "demo.ts\noffset: 0\nlimit: 0",
    ),
  ).toBeDefined();
  expect(screen.getByText("Search result")).toBeDefined();
  expect(screen.queryByText("2 matches")).toBeNull();
  expect(document.querySelector("script")).toBeNull();
});

test("submitted plans label recorded statuses and preserve extra arguments", () => {
  render(
    inputBody(
      "plan",
      JSON.stringify({
        plan: [
          { step: "检查输入", status: "pending" },
          { step: "Check output", status: "in_progress" },
          { step: "Report", status: "completed" },
        ],
        explanation: "Synthetic submission",
      }),
    ),
  );
  expect(screen.getByText("Submitted plan")).toBeDefined();
  expect(screen.getByText("Pending")).toBeDefined();
  expect(screen.getByText("In progress")).toBeDefined();
  expect(screen.getByText("Completed")).toBeDefined();
  expect(screen.getByText(/Synthetic submission/u)).toBeDefined();
});

/** The Wrap or Copy button inside the code block that shows `region`, a `Code` region. */
function blockButton(region: HTMLElement | undefined, name: string): HTMLElement {
  const block = region?.parentElement;
  if (block === null || block === undefined) throw new Error("no code block");
  return within(block).getByRole("button", { name });
}

test("full-source reveal precedes parsing and preserves each block's copy, wrap and same-index source identity", async () => {
  const reads: unknown[] = [];
  server.use(
    getRevealSecretsMockHandler(({ request }) => {
      reads.push(new URL(request.url).pathname);
      return { secrets: ['synthetic "quoted"\nsecret'] };
    }),
  );
  const copy = vi.fn().mockResolvedValue(undefined);
  vi.spyOn(navigator.clipboard, "writeText").mockImplementation(copy);
  const code = JSON.stringify({
    old_string: "[secret:generic-api-key:0]",
    new_string: "replacement",
  });
  renderWithSource(
    <>
      {inputBody("file_edit", code)}
      <ToolBody
        tool={{ ...BASH, category: "file_edit" }}
        kind="result"
        code="[secret:generic-api-key:0]"
        source={{
          sessionId: "synthetic-session",
          source: "tool_result",
          id: "synthetic-result",
          revision: CONTENT_REVISION,
        }}
      />
    </>,
  );
  await screen.findByText("Requested change");
  expect(reads).toEqual([]);
  // The old string's block, the first: its own Wrap and Copy, over its own text.
  const oldString = () => screen.getAllByRole("region", { name: "Code" })[0];
  const wrap = blockButton(oldString(), "Wrap lines");
  fireEvent.click(wrap);
  fireEvent.click(blockButton(oldString(), "Copy"));
  await screen.findByRole("button", { name: "Copied" });
  expect(copy).toHaveBeenLastCalledWith("[secret:generic-api-key:0]");
  // The complete arguments copy whole from their own block once opened.
  const details = screen.getByText("Complete arguments").closest("details");
  if (details === null) throw new Error("no complete arguments");
  details.open = true;
  fireEvent.click(within(details).getByRole("button", { name: "Copy" }));
  await waitFor(() =>
    expect(copy).toHaveBeenLastCalledWith(JSON.stringify(JSON.parse(code), null, 2)),
  );
  const [revealInput] = screen.getAllByRole("button", { name: "Reveal 1 secret" });
  if (revealInput === undefined) throw new Error("no input reveal");
  fireEvent.click(revealInput);
  await screen.findByText(
    (_, node) => node?.tagName === "CODE" && node.textContent === 'synthetic "quoted"\nsecret',
  );
  expect(wrap.getAttribute("aria-pressed")).toBe("true");
  // A copy of the masked text no longer shows as copied once the block shows the revealed text.
  expect(screen.queryByRole("button", { name: "Copied" })).toBeNull();
  expect(reads).toEqual(["/api/v0/sessions/synthetic-session/secrets/message/synthetic-input"]);
  fireEvent.click(blockButton(oldString(), "Copy"));
  await waitFor(() => expect(copy).toHaveBeenLastCalledWith('synthetic "quoted"\nsecret'));
  fireEvent.click(within(details).getByRole("button", { name: "Copy" }));
  await waitFor(() =>
    expect(copy).toHaveBeenLastCalledWith(
      JSON.stringify(
        { old_string: 'synthetic "quoted"\nsecret', new_string: "replacement" },
        null,
        2,
      ),
    ),
  );
  fireEvent.click(screen.getByRole("button", { name: "Reveal 1 secret" }));
  await waitFor(() =>
    expect(reads).toEqual([
      "/api/v0/sessions/synthetic-session/secrets/message/synthetic-input",
      "/api/v0/sessions/synthetic-session/secrets/tool_result/synthetic-result",
    ]),
  );
});

test("failed reveal is retryable and clipboard rejection is visible", async () => {
  server.use(
    http.get(
      "*/api/v0/sessions/synthetic-session/secrets/message/synthetic-input",
      () => new HttpResponse(null, { status: 500 }),
    ),
  );
  renderWithSource(<>{inputBody("file_read", '{"path":"[secret:generic-api-key:0]"}')}</>);
  await screen.findByText("Read request");
  const copy = vi
    .spyOn(navigator.clipboard, "writeText")
    .mockRejectedValue(new Error("synthetic clipboard failure"));
  fireEvent.click(blockButton(screen.getAllByRole("region", { name: "Code" })[0], "Copy"));
  await screen.findByRole("button", { name: "Copy failed" });
  expect(copy).toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Reveal 1 secret" }));
  await screen.findByText("can't reveal");
  server.use(getRevealSecretsMockHandler({ secrets: ["demo.ts"] }));
  fireEvent.click(screen.getByRole("button", { name: "Reveal 1 secret" }));
  await screen.findByText("demo.ts");
});

test("raw patch reveal preserves literal quotes and newlines rather than JSON escapes", async () => {
  server.use(getRevealSecretsMockHandler({ secrets: ['synthetic "quote"\nnext'] }));
  renderWithSource(
    inputBody("file_edit", "*** Begin Patch\n+ [secret:generic-api-key:0]\n*** End Patch"),
  );
  fireEvent.click(await screen.findByRole("button", { name: "Reveal 1 secret" }));
  await screen.findByText(
    (_, node) =>
      node?.tagName === "CODE" &&
      node.textContent === '*** Begin Patch\n+ synthetic "quote"\nnext\n*** End Patch',
  );
});

test.each(["mcp", "subagent", "skill"] as const)(
  "$tool_kind uses its declared category without changing generic MCP or subagent bodies",
  (toolKind) => {
    render(
      <ToolBody
        tool={{ ...BASH, category: "file_edit", tool_kind: toolKind }}
        kind="input"
        code='{"old_string":"a","new_string":"b"}'
        source={{
          sessionId: "synthetic-session",
          source: "message",
          id: "synthetic-input",
          revision: CONTENT_REVISION,
        }}
      />,
    );
    expect(screen.queryByText("Requested change") !== null).toBe(toolKind === "skill");
  },
);
