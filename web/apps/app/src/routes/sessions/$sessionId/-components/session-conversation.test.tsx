import { getMessagesMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import {
  QueryClient,
  QueryClientProvider,
  useInfiniteQuery,
  useQuery,
} from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { conversation } from "./conversation-entries";
import { SessionConversation } from "./session-conversation";
import { blocks, message, text } from "./session-fixtures";
import { changedMessagesOptions, messagesOptions, useEveryPage } from "./session-queries";

const SESSION_ID = "00000000000000000000000000000001";
const server = setupServer();
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.restoreAllMocks();
});
afterAll(() => server.close());

function Transcript() {
  const messages = useInfiniteQuery(messagesOptions(SESSION_ID));
  useEveryPage(messages);
  const changedMessages = useQuery({
    ...changedMessagesOptions(SESSION_ID, () => null),
    enabled: false,
  });
  return (
    <SessionConversation
      sessionId={SESSION_ID}
      messages={messages}
      changedMessages={changedMessages}
      thread={messages.data === undefined ? null : conversation(messages.data)}
      steps={new Map()}
      turns={new Map()}
      isRunning={false}
      onOpenStep={() => undefined}
      actionsSlot={null}
    />
  );
}

/** The transcript at `path`, read through the mocked messages; returns its query client. */
function renderTranscript(path = "/"): QueryClient {
  const router = createRouter({
    routeTree: createRootRoute({ component: Transcript }),
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return client;
}

test("the keyboard-scrollable transcript retains plain content and lands a paged turn deep link", async () => {
  const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
  server.use(
    getMessagesMockHandler(({ request }) => {
      if (new URL(request.url).searchParams.get("page_token") === "second") {
        return {
          items: [
            message("second-prompt", "user", blocks(text("Second exact prompt")), { turnId: "t2" }),
          ],
          next_page_token: null,
        };
      }
      return {
        items: [
          message("first-prompt", "user", blocks(text("**Keep the prompt plain**")), {
            turnId: "t1",
          }),
          {
            ...message(
              "harness",
              "user",
              blocks(text("<system-reminder> Keep this harness line")),
              { turnId: "t1" },
            ),
            is_injected: true,
          },
        ],
        next_page_token: "second",
      };
    }),
  );
  renderTranscript("/#turn-second-prompt");
  const pane = await screen.findByRole("region", { name: "Conversation transcript" });
  expect(await within(pane).findByText("Second exact prompt")).toBeDefined();
  const plain = within(pane).getByText("**Keep the prompt plain**");
  expect(plain.querySelector("strong")).toBeNull();
  expect(within(pane).getByText("<system-reminder> Keep this harness line")).toBeDefined();
  const target = within(pane).getByRole("region", { name: "Turn 2" });
  expect(target.id).toBe("turn-second-prompt");
  await waitFor(() => expect(scroll.mock.contexts.at(-1)).toBe(target));
  expect(scroll).toHaveBeenLastCalledWith({ block: "start" });
  pane.focus();
  expect(document.activeElement).toBe(pane);
});

test("only what the model said is formatted: prompts, thinking and an API error stay as written", async () => {
  server.use(
    getMessagesMockHandler({
      items: [
        message("m1", "user", blocks(text("Rename **prompt** to `ask`")), { turnId: "t1" }),
        message(
          "m2",
          "assistant",
          blocks({ type: "thinking", text: "Is **thinking** enough?" }, text("Renamed **reply**")),
          { turnId: "t1" },
        ),
        {
          ...message("m3", "assistant", blocks(text("API Error: **overloaded**")), {
            turnId: "t1",
          }),
          is_api_error: true,
        },
        message("m4", "system", blocks(text("Compacted **summary**")), { turnId: "t1" }),
      ],
      next_page_token: null,
    }),
  );
  renderTranscript();
  const pane = await screen.findByRole("region", { name: "Conversation transcript" });
  expect((await within(pane).findByText("reply")).tagName).toBe("STRONG");
  expect(pane.querySelectorAll("strong, article code")).toHaveLength(1);
  for (const written of [
    "Rename **prompt** to `ask`",
    "Is **thinking** enough?",
    "API Error: **overloaded**",
    "Compacted **summary**",
  ]) {
    expect(within(pane).getByText(written)).toBeDefined();
  }
});

test("a tool call's row and a run's row open from their own summary, which holds no other control", async () => {
  const calls = ["Read", "Edit", "Bash", "Grep"].map((name, index) =>
    message(
      `use-${name}`,
      "assistant",
      blocks({ type: "tool_use", tool_call_id: `call-${index}`, name, input: "{}" }),
      { turnId: "t1" },
    ),
  );
  server.use(
    getMessagesMockHandler({
      items: [message("prompt", "user", blocks(text("Fix the test")), { turnId: "t1" }), ...calls],
      next_page_token: null,
    }),
  );
  renderTranscript();

  // A long clean run starts folded; its row is the summary, so a press on it opens the run.
  const run = (await screen.findByText("4 tool calls")).closest("summary");
  if (run === null) throw new Error("the run has no summary row");
  expect(within(run).queryByRole("button")).toBeNull();
  // The row's chevron turns as the run opens.
  const isOpen = () => run.querySelector("[data-tree-chevron]")?.getAttribute("data-expanded");
  expect(isOpen()).toBe("false");
  fireEvent.click(run);
  await waitFor(() => expect(isOpen()).toBe("true"));
  const read = (await screen.findByText("Read")).closest("summary");
  if (read === null) throw new Error("the call has no summary row");
  expect(within(read).queryByRole("button")).toBeNull();
  // A call's arguments mount only once its row opens.
  const call = read.closest("details");
  if (call === null) throw new Error("the call's row is no disclosure");
  expect(within(call).queryByText("Arguments")).toBeNull();
  fireEvent.click(read);
  expect(await within(call).findByText("Arguments")).toBeDefined();
});

test("a folded run opens when one of its calls fails after it was drawn, and stays as the reader leaves it", async () => {
  const calls = ["Read", "Edit", "Bash", "Grep"].map((name, index) =>
    message(
      `use-${name}`,
      "assistant",
      blocks({ type: "tool_use", tool_call_id: `call-${index}`, name, input: "{}" }),
      { turnId: "t1" },
    ),
  );
  const failed = (index: number) =>
    message(
      `result-${String(index)}`,
      "user",
      blocks({
        type: "tool_result",
        tool_call_id: `call-${String(index)}`,
        content: { kind: "inline", text: "exit 1" },
        is_error: true,
      }),
      { turnId: "t1" },
    );
  const prompt = message("prompt", "user", blocks(text("Fix the test")), { turnId: "t1" });
  server.use(getMessagesMockHandler({ items: [prompt, ...calls], next_page_token: null }));
  const client = renderTranscript();
  const run = (await screen.findByText("4 tool calls")).closest("summary");
  if (run === null) throw new Error("the run has no summary row");
  const isOpen = () =>
    run.querySelector("[data-tree-chevron]")?.getAttribute("data-expanded") === "true";
  expect(isOpen()).toBe(false);

  server.use(
    getMessagesMockHandler({ items: [prompt, ...calls, failed(0)], next_page_token: null }),
  );
  await client.refetchQueries();
  expect(await within(run).findByText("1 failed")).toBeDefined();
  expect(isOpen()).toBe(true);

  // The reader folds it again; a second failure leaves it folded.
  fireEvent.click(run);
  await waitFor(() => expect(isOpen()).toBe(false));
  server.use(
    getMessagesMockHandler({
      items: [prompt, ...calls, failed(0), failed(1)],
      next_page_token: null,
    }),
  );
  await client.refetchQueries();
  expect(await within(run).findByText("2 failed")).toBeDefined();
  expect(isOpen()).toBe(false);
});
