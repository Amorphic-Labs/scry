import { getListMetricsMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { getSessionPageMockHandler } from "@scry/api/endpoints/notifications/notifications.msw";
import {
  getCallRequestMockHandler,
  getGetSessionMockHandler,
  getListSessionsMockHandler,
  getRevealSecretsMockHandler,
  getMessagesMockHandler,
  getTimelineMockHandler,
  getTurnCostsMockHandler,
} from "@scry/api/endpoints/sessions/sessions.msw";
import {
  getCallRequestUrl,
  getGetSessionUrl,
  getMessagesUrl,
  getTimelineUrl,
} from "@scry/api/endpoints/sessions/sessions";
import type {
  Message,
  MessagePage,
  RequestItem,
  RequestSettings,
  RequestShape,
  SessionListItem,
  SessionPage,
  SessionTree,
  StepDetail,
  TimelinePage,
  ToolResultContent,
} from "@scry/api/model";
import { focusManager } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import {
  act,
  cleanup,
  configure,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { HttpResponse, delay, http } from "msw";
import { setupServer } from "msw/node";
import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  expect,
  onTestFinished,
  test,
  vi,
} from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { holdAnswer } from "#/hold-answer";
import { setAppearance } from "#/lib/appearance";
import { BILLING_UNKNOWN_REASON } from "#/lib/billing";
import { NO_VALUE } from "#/components/charts/format";
import { getRouter } from "#/router";
import { shellHandlers } from "#/test-shell";
import {
  listItem,
  refocus,
  sessionSummary,
  treeRollup,
} from "#/routes/sessions/-components/session-fixtures";
import {
  BASH,
  CONTENT_REVISION,
  LLM_CALL,
  TURN,
  blocks,
  message,
  sessionDetail,
  step,
  text,
} from "./session-fixtures";
import { liveFeedUrl } from "#/lib/live-feed";
import type * as LiveFeed from "#/lib/live-feed";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing.
vi.mock(import("#/components/charts/echarts-engine"));

/** A live feed the page opened: the address it asked for, and what the server does with it. */
interface FakeFeed {
  readonly url: URL;
  isClosed: boolean;
  /** Accepts the subscription, as the server's first answer does. */
  open: () => void;
  /** Loses the connection before the browser reconnects. */
  disconnect: () => void;
  /** Sends `event`, numbered `id`, or with no number for null. */
  send: (event: object, id: string | null) => void;
}

/** The live feeds the page opened, oldest first. */
const feeds = vi.hoisted((): FakeFeed[] => []);

// happy-dom has no `EventSource`, so the page opens feeds a test drives.
vi.mock("#/lib/live-feed", async (importOriginal) => ({
  ...(await importOriginal<typeof LiveFeed>()),
  openLiveFeed: (query: LiveFeed.LiveQuery) => fakeFeed(query),
}));

function fakeFeed(query: LiveFeed.LiveQuery): LiveFeed.LiveFeed {
  const listeners: Record<
    "open" | "error" | "message",
    Array<(event: MessageEvent<string>) => void>
  > = {
    open: [],
    error: [],
    message: [],
  };
  const feed: FakeFeed = {
    url: new URL(liveFeedUrl(query), "http://localhost"),
    isClosed: false,
    open: () => {
      for (const listener of listeners.open) listener(new MessageEvent("open"));
    },
    disconnect: () => {
      for (const listener of listeners.error) listener(new MessageEvent("error"));
    },
    send: (event, id) => {
      const sent = new MessageEvent("message", {
        data: JSON.stringify(event),
        lastEventId: id ?? "",
      });
      for (const listener of listeners.message) listener(sent);
    },
  };
  feeds.push(feed);
  return {
    addEventListener: (
      type: keyof typeof listeners,
      listener: (event: MessageEvent<string>) => void,
    ) => {
      listeners[type].push(listener);
    },
    close: () => {
      feed.isClosed = true;
    },
  };
}

/** The live feed the page opened last. */
function liveFeed(): FakeFeed {
  const feed = feeds.at(-1);
  if (feed === undefined) throw new Error("the page opened no live feed");
  return feed;
}

/** Sends `event` on the page's live feed, numbered `id`, or with no number for null. */
function sendLive(event: object, id: string | null) {
  act(() => {
    liveFeed().send(event, id);
  });
}

/** How long a read the page started takes at most to arrive, so a test can tell none started. */
const READ_WINDOW_MS = 300;

/** Waits until any read the page started would have arrived. */
async function waitPastAnyRead() {
  await new Promise((resolve) => {
    // test-wait: observe a quiet window for unexpected refetches.
    setTimeout(resolve, READ_WINDOW_MS);
  });
}

/**
 * A change to `part` of session `sessionId`, this page's by default: a transcript's from `from`,
 * and facts naming this page's session as their tree.
 */
function sessionChange(
  change:
    | { part: "transcript"; from: string; sessionId?: string }
    | { part: "facts" | "steps" | "costs"; sessionId?: string },
) {
  const { sessionId = SESSION_ID, ...part } = change;
  const tree = part.part === "facts" ? { tree_id: SESSION_ID } : {};
  return { kind: "session_changed", session_id: sessionId, ...part, ...tree };
}

/** Hides or shows the tab, as switching to another browser tab and back does. */
function setTabVisibility(visibility: DocumentVisibilityState) {
  vi.spyOn(document, "visibilityState", "get").mockReturnValue(visibility);
  act(() => {
    document.dispatchEvent(new Event("visibilitychange"));
  });
}

const server = setupServer(...shellHandlers);

// Each test renders the whole app and loads the page's chunk, which takes seconds on a busy
// machine, so both the test and each query that waits for the page get longer than their defaults.
const RENDER_TIMEOUT = { timeout: 20_000 };
configure({ asyncUtilTimeout: 15_000 });

// The transcript's warning icon, named by its caveat, while later pages load.
const STILL_LOADING_TRANSCRIPT =
  "The transcript is still loading, so its later turns are missing for now.";

const SESSION_ID = "a".repeat(32);
const PARENT_ID = "b".repeat(32);

/** The three turns most tests read, a minute apart. */
const TURNS = [
  step("t1", TURN, { startSecond: 0, durationSeconds: 30 }),
  step("t2", TURN, { startSecond: 60, durationSeconds: 30 }),
  step("t3", TURN, { startSecond: 120, durationSeconds: 30 }),
];

function messagePage(items: Message[]) {
  return { items, next_page_token: null };
}

function sessionPage(items: SessionListItem[]): SessionPage {
  return {
    items,
    next_page_token: null,
    session_count: items.length,
    as_of: "2026-11-01T03:00:00Z",
    facets: { harness: [], status: [], model: [], cwd: [], project: [] },
  };
}

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
// What a test doesn't answer itself; a test's own `server.use` takes precedence.
beforeEach(() => {
  vi.mocked(mountChart).mockReturnValue({
    setOption: () => undefined,
    dispose: () => undefined,
    showTipAt: () => undefined,
    hideTip: () => undefined,
  });
  server.use(
    // The top bar's time controls read the install's metric time zones.
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getGetSessionMockHandler(sessionDetail({ id: SESSION_ID })),
    getTimelineMockHandler({ items: TURNS, next_page_token: null }),
    getMessagesMockHandler(messagePage([])),
    getCallRequestMockHandler({ status: "not_recorded", reason: "no_record" }),
    // The newer and older sessions' reads find none.
    getListSessionsMockHandler(sessionPage([])),
  );
});
afterEach(() => {
  cleanup();
  focusManager.setFocused(undefined);
  server.resetHandlers();
  vi.restoreAllMocks();
  feeds.length = 0;
});
afterAll(() => {
  server.close();
});

function renderPage(path: string) {
  const router = getRouter();
  router.update({ ...router.options, history: createMemoryHistory({ initialEntries: [path] }) });
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={router} />, { container: document });
  return router;
}

/** Opens the first recorded step beneath the Session aggregate through the tree's keys. */
async function openFirstStep() {
  const tree = await screen.findByRole("tree", { name: "Steps" });
  fireEvent.keyDown(tree, { key: "Home" });
  fireEvent.keyDown(tree, { key: "ArrowRight" });
}

test(
  "an address with the start of an id opens the session under its whole id",
  RENDER_TIMEOUT,
  async () => {
    const router = renderPage("/sessions/0197c0de?tab=timeline");
    await screen.findByRole("tree", { name: "Steps" });
    expect(router.state.location.pathname).toBe(`/sessions/${SESSION_ID}`);
    expect(router.state.location.search).toMatchObject({ tab: "timeline" });
  },
);

test(
  "a session holds its notifications only while its tab is in front",
  RENDER_TIMEOUT,
  async () => {
    const pages: Array<string | null> = [];
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    server.use(
      getSessionPageMockHandler(async ({ request }) => {
        pages.push((await request.json()).session_id);
      }),
    );
    renderPage(`/sessions/${SESSION_ID}`);
    await waitFor(() => expect(pages.at(-1)).toBe(SESSION_ID));
    setTabVisibility("hidden");
    await waitFor(() => expect(pages.at(-1)).toBeNull());
    setTabVisibility("visible");
    await waitFor(() => expect(pages.at(-1)).toBe(SESSION_ID));
    globalThis.dispatchEvent(new Event("pagehide"));
    await waitFor(() => expect(pages.at(-1)).toBeNull());
  },
);

test(
  "the trace inspector navigates filtered rows, copies identity and closes with focus",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const copy = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
    server.use(
      getTimelineMockHandler({
        items: [step("call-a", BASH), step("model", LLM_CALL), step("call-b", BASH)],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    fireEvent.click(screen.getByRole("button", { name: /Tools/u }));
    fireEvent.keyDown(tree, { key: "Home" });
    const inspector = screen.getByRole("region", { name: "Selected step" });
    expect(
      within(inspector).getByRole("button", { name: "Previous step" }).hasAttribute("disabled"),
    ).toBe(true);
    fireEvent.click(within(inspector).getByRole("button", { name: "Next step" }));
    expect(within(inspector).getByText("call-b")).toBeDefined();
    expect(
      within(inspector).getByRole("button", { name: "Next step" }).hasAttribute("disabled"),
    ).toBe(true);
    fireEvent.click(within(inspector).getByRole("button", { name: "Copy step ID" }));
    expect(copy).toHaveBeenCalledWith("call-b");
    fireEvent.keyDown(inspector, { key: "Escape" });
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
    expect(document.activeElement).toBe(tree);
    fireEvent.keyDown(tree, { key: "k" });
    expect(
      within(screen.getByRole("region", { name: "Selected step" })).getByText("call-a"),
    ).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Close inspector" }));
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
  },
);

test(
  "the trace inspector joins exact tool IDs and keeps masked content behind reveal",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({ items: [step("exact", BASH)], next_page_token: null }),
      getMessagesMockHandler(
        messagePage([
          message(
            "args",
            "assistant",
            blocks({
              type: "tool_use",
              tool_call_id: "exact",
              name: "Bash",
              input: '{"command":"printf [secret:generic-api-key:0]"}',
            }),
          ),
          message(
            "neighbor",
            "user",
            blocks({
              type: "tool_result",
              tool_call_id: "other",
              content: { kind: "inline", text: "unrelated neighboring result" },
              is_error: false,
            }),
          ),
          message(
            "output",
            "user",
            blocks({
              type: "tool_result",
              tool_call_id: "exact",
              content: { kind: "inline", text: "exact output" },
              is_error: true,
            }),
          ),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText("exact output")).toBeDefined();
    expect(inspector.queryByText("unrelated neighboring result")).toBeNull();
    expect(inspector.getByText("Result, an error")).toBeDefined();
    expect(inspector.getByRole("button", { name: "Reveal 1 secret" })).toBeDefined();
  },
);

test.each([
  {
    category: "file_edit",
    input: { old_string: "before", new_string: "after", file_path: "src/demo.ts" },
  },
  {
    category: "file_read",
    input: { file_path: "src/demo.ts", offset: 0, limit: 10 },
  },
  { category: "code_search", input: { pattern: "demo", path: "src" } },
  {
    category: "plan",
    input: { plan: [{ step: "Check synthetic input", status: "in_progress" }] },
  },
] as const)(
  "rich $category bodies keep requests separate from errors on both surfaces",
  RENDER_TIMEOUT,
  async ({ category, input }) => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({
        items: [step("rich", { ...BASH, name: "Synthetic tool", category })],
        next_page_token: null,
      }),
      getMessagesMockHandler(
        messagePage([
          message(
            "rich-input",
            "assistant",
            blocks({
              type: "tool_use",
              tool_call_id: "rich",
              name: "Synthetic tool",
              input: JSON.stringify(input),
            }),
          ),
          message(
            "rich-output",
            "user",
            blocks({
              type: "tool_result",
              tool_call_id: "rich",
              content: { kind: "inline", text: "Recorded rejection" },
              is_error: true,
            }),
          ),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    // Both surfaces title the request "Arguments", apart from the result's error.
    expect(await inspector.findByText("Arguments")).toBeDefined();
    expect(inspector.getByText("Recorded rejection")).toBeDefined();
    expect(inspector.getByText("Result, an error")).toBeDefined();
    fireEvent.click(screen.getByRole("tab", { name: /^Conversation/u }));
    // The Timeline stays mounted, hidden, so the Conversation's own panel is the one in view once
    // the switch has drawn.
    await waitFor(() => {
      expect(screen.queryByRole("tree", { name: "Steps" })).toBeNull();
    });
    const conversation = within(await screen.findByRole("tabpanel"));
    openDetails(await conversation.findByText("Synthetic tool"));
    expect(await conversation.findByText("Arguments")).toBeDefined();
    expect(conversation.getByText("Recorded rejection")).toBeDefined();
  },
);

test.each([
  { label: "empty", input: "", result: "", expected: "Empty result" },
  {
    label: "unstored",
    input: "{}",
    result: { kind: "unstored", row_id: "call" } as const,
    expected: "Result not stored yet",
  },
  {
    label: "unmatched",
    input: null,
    result: undefined,
    expected: "No result found",
  },
])(
  "the trace inspector distinguishes $label content",
  RENDER_TIMEOUT,
  async ({ input, result, expected }) => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({ items: [step("call", BASH)], next_page_token: null }),
      getMessagesMockHandler(
        messagePage([
          ...(input === null ? [] : [toolUse("call", "Bash", input)]),
          ...(result === undefined ? [] : [toolResult("call", result)]),
          toolResult(null, "unmatched native result"),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText(expected)).toBeDefined();
    if (input === "") expect(inspector.getByText("Empty arguments")).toBeDefined();
    if (input === null) expect(inspector.getByText("No arguments found")).toBeDefined();
    expect(inspector.queryByText("unmatched native result")).toBeNull();
  },
);

test(
  "tool content names loading, pending and failed reads without losing selection",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    let failMessages: (() => void) | undefined;
    const response = new Promise<void>((resolve) => {
      failMessages = resolve;
    });
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          status: "unknown",
          end: null,
          last_activity_at: new Date().toISOString(),
        }),
      ),
      getTimelineMockHandler({
        items: [step("pending", BASH, { durationSeconds: null })],
        next_page_token: null,
      }),
      http.get(`*${getMessagesUrl(SESSION_ID)}`, async () => {
        await response;
        return HttpResponse.json(
          { title: "Content unavailable", detail: "Messages failed", status: 503 },
          { status: 503 },
        );
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(inspector.getByText("Loading tool content…")).toBeDefined();
    expect(await inspector.findByText("Result pending")).toBeDefined();
    failMessages?.();
    expect((await inspector.findByRole("alert")).textContent).toContain(
      "Tool content failed to load",
    );
    expect(inspector.getByRole("button", { name: "Retry" })).toBeDefined();
    expect(inspector.getByText("pending")).toBeDefined();
  },
);

test(
  "the inspector preserves long code controls, masked copy and nested Escape handling",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const copy = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
    const output = `${"long output\n".repeat(20)}[secret:generic-api-key:0]`;
    server.use(
      getTimelineMockHandler({ items: [step("long", BASH)], next_page_token: null }),
      getMessagesMockHandler(messagePage([toolResult("long", output)])),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    const wrap = await inspector.findByRole("button", { name: "Wrap lines" });
    // The inspector opens its code wrapped, so a click unwraps it.
    expect(wrap.getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(wrap);
    expect(wrap.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(inspector.getByRole("button", { name: "Copy" }));
    expect(copy).toHaveBeenCalledWith(output);
    fireEvent.click(inspector.getByRole("button", { name: "Show more" }));
    expect(inspector.getByRole("button", { name: "Show less" })).toBeDefined();
    wrap.addEventListener("keydown", (event) => event.preventDefault(), { once: true });
    fireEvent.keyDown(wrap, { key: "Escape" });
    expect(screen.getByRole("region", { name: "Selected step" })).toBeDefined();
    fireEvent.keyDown(wrap, { key: "Escape" });
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
  },
);

test(
  "revealing tool output resets copy feedback to the displayed text",
  RENDER_TIMEOUT,
  async () => {
    const copy = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
    const masked = "output [secret:generic-api-key:0]";
    server.use(
      getTimelineMockHandler({ items: [step("masked", BASH)], next_page_token: null }),
      getMessagesMockHandler(messagePage([toolResult("masked", masked)])),
      getRevealSecretsMockHandler({ secrets: ["synthetic-revealed-value"] }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    fireEvent.click(await inspector.findByRole("button", { name: "Copy" }));
    expect(copy).toHaveBeenLastCalledWith(masked);
    expect(await inspector.findByRole("button", { name: "Copied" })).toBeDefined();
    fireEvent.click(inspector.getByRole("button", { name: "Reveal 1 secret" }));
    expect(await inspector.findByText("output synthetic-revealed-value")).toBeDefined();
    expect(inspector.getByRole("button", { name: "Copy" })).toBeDefined();
    expect(inspector.queryByRole("button", { name: "Copied" })).toBeNull();
    fireEvent.click(inspector.getByRole("button", { name: "Copy" }));
    expect(copy).toHaveBeenLastCalledWith("output synthetic-revealed-value");
    expect(await inspector.findByRole("button", { name: "Copied" })).toBeDefined();
  },
);

test("closing a cross-tab selection permits the same step to reopen", RENDER_TIMEOUT, async () => {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
  server.use(getTimelineMockHandler({ items: [step("same", BASH)], next_page_token: null }));
  renderPage(`/sessions/${SESSION_ID}?tab=tail`);
  const openTailStep = async () => {
    fireEvent.click(
      within(await screen.findByRole("list", { name: "Events" })).getAllByRole("button")[0] ??
        document.body,
    );
    return screen.findByRole("region", { name: "Selected step" });
  };
  await openTailStep();
  fireEvent.click(screen.getByRole("button", { name: "Close inspector" }));
  fireEvent.click(screen.getByRole("tab", { name: /Live tail/u }));
  expect(within(await openTailStep()).getByText("same")).toBeDefined();
});

test.each([false, true])(
  "the inspector keeps keyboard focus across its breakpoint when browser blur is %s",
  RENDER_TIMEOUT,
  async (blursHiddenTree) => {
    const matchMedia = globalThis.matchMedia.bind(globalThis);
    const narrow = matchMedia("(max-width: 1100px)");
    let isNarrow = false;
    vi.spyOn(narrow, "matches", "get").mockImplementation(() => isNarrow);
    vi.spyOn(globalThis, "matchMedia").mockImplementation((query) =>
      query === narrow.media ? narrow : matchMedia(query),
    );
    server.use(getTimelineMockHandler({ items: [step("tool", BASH)], next_page_token: null }));
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    tree.focus();
    fireEvent.keyDown(tree, { key: "j" });
    const inspector = screen.getByRole("region", { name: "Selected step" });
    expect(document.activeElement).toBe(tree);

    act(() => {
      isNarrow = true;
      // Browsers can release focus before dispatching the query's change event.
      if (blursHiddenTree) tree.blur();
      narrow.dispatchEvent(new Event("change"));
    });
    expect(document.activeElement).toBe(inspector);
    fireEvent.keyDown(inspector, { key: "Escape" });
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
    expect(document.activeElement).toBe(tree);

    act(() => {
      isNarrow = false;
      narrow.dispatchEvent(new Event("change"));
    });
    fireEvent.keyDown(tree, { key: "j" });
    const search = screen.getByRole("searchbox", { name: "Find a step" });
    search.focus();
    act(() => {
      isNarrow = true;
      narrow.dispatchEvent(new Event("change"));
    });
    expect(document.activeElement).toBe(search);
  },
);

test.each(["commit", "pull request"])(
  "focus on a Git %s moves to the inspector when the whole waterfall hides",
  RENDER_TIMEOUT,
  async (kind) => {
    const matchMedia = globalThis.matchMedia.bind(globalThis);
    const narrow = matchMedia("(max-width: 1100px)");
    let isNarrow = false;
    vi.spyOn(narrow, "matches", "get").mockImplementation(() => isNarrow);
    vi.spyOn(globalThis, "matchMedia").mockImplementation((query) =>
      query === narrow.media ? narrow : matchMedia(query),
    );
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          artifacts: [
            {
              kind: "pull_request",
              role: "opened" as const,
              repository: "acme/notes",
              number: 72,
              title: null,
              url: "https://example.com/acme/notes/pull/72",
              first_seen_at: "2026-11-01T01:01:00Z",
              last_seen_at: "2026-11-01T01:01:00Z",
            },
          ],
        }),
      ),
      getTimelineMockHandler({
        items: [
          step("tool", BASH),
          step(
            "commit",
            { ...BASH, shell_stages: [{ program: "git", subcommand: "commit" }] },
            { startSecond: 30 },
          ),
        ],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    fireEvent.keyDown(tree, { key: "Home" });
    const git =
      kind === "commit"
        ? screen.getByRole("button", { name: /^Commit/u })
        : screen.getByRole("link", { name: /^Pull request/u });
    git.focus();
    if (kind === "commit") fireEvent.click(git);
    expect(document.activeElement).toBe(git);
    act(() => {
      isNarrow = true;
      narrow.dispatchEvent(new Event("change"));
    });
    const inspector = screen.getByRole("region", { name: "Selected step" });
    expect(document.activeElement).toBe(inspector);
    fireEvent.keyDown(inspector, { key: "Escape" });
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
    expect(document.activeElement).toBe(tree);
    fireEvent.keyDown(tree, { key: "j" });
    expect(screen.getByRole("region", { name: "Selected step" })).toBeDefined();

    for (const control of [
      screen.getByRole("searchbox", { name: "Find a step" }),
      screen.getByRole("button", { name: "Fold every step" }),
      screen.getByRole("button", { name: "Close inspector" }),
    ]) {
      act(() => {
        isNarrow = false;
        narrow.dispatchEvent(new Event("change"));
      });
      control.focus();
      act(() => {
        isNarrow = true;
        narrow.dispatchEvent(new Event("change"));
      });
      expect(document.activeElement).toBe(control);
    }
  },
);

test.each(["search", "filter", "fold"])(
  "restoring a selected step through %s keeps focus on the timeline control",
  RENDER_TIMEOUT,
  async (control) => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const matchMedia = globalThis.matchMedia.bind(globalThis);
    const narrow = matchMedia("(max-width: 1100px)");
    vi.spyOn(narrow, "matches", "get").mockReturnValue(true);
    vi.spyOn(globalThis, "matchMedia").mockImplementation((query) =>
      query === narrow.media ? narrow : matchMedia(query),
    );
    server.use(
      getTimelineMockHandler({
        items: [
          step("turn", TURN, { durationSeconds: 60 }),
          step("tool", BASH, { turnId: "turn", startSecond: 1 }),
          step("model", LLM_CALL, { turnId: "turn", startSecond: 2 }),
        ],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    tree.focus();
    fireEvent.keyDown(tree, { key: "Home" });
    fireEvent.keyDown(tree, { key: "ArrowRight" });
    fireEvent.keyDown(screen.getByRole("region", { name: "Selected step" }), { key: "j" });
    expect(document.activeElement).toBe(screen.getByRole("region", { name: "Selected step" }));

    let restoredControl: HTMLElement;
    if (control === "search") {
      restoredControl = screen.getByRole("searchbox", { name: "Find a step" });
      restoredControl.focus();
      fireEvent.change(restoredControl, { target: { value: "zzzzzznomatch" } });
      expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
      expect(document.activeElement).toBe(restoredControl);
      fireEvent.change(restoredControl, { target: { value: "" } });
    } else {
      const hide =
        control === "filter"
          ? within(screen.getByRole("group", { name: "Show" })).getByRole("button", {
              name: /^Model calls/u,
            })
          : screen.getByRole("button", { name: "Fold every step" });
      hide.focus();
      fireEvent.click(hide);
      expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
      expect(document.activeElement).toBe(hide);
      restoredControl =
        control === "filter"
          ? within(screen.getByRole("group", { name: "Show" })).getByRole("button", {
              name: /^All/u,
            })
          : screen.getByRole("button", { name: "Unfold every step" });
      restoredControl.focus();
      fireEvent.click(restoredControl);
    }
    const inspector = screen.getByRole("region", { name: "Selected step" });
    expect(within(inspector).getByRole("heading").textContent).toBe("Bash");
    expect(document.activeElement).toBe(restoredControl);
    // A fold button's tooltip, open on its focus, takes the first Escape.
    if (control === "fold") fireEvent.keyDown(restoredControl, { key: "Escape" });
    fireEvent.keyDown(restoredControl, { key: "Escape" });
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
    expect(document.activeElement).toBe(tree);
  },
);

test(
  "closing a narrow inspector restores its last far row in the filtered waterfall",
  RENDER_TIMEOUT,
  async () => {
    const matchMedia = globalThis.matchMedia.bind(globalThis);
    const narrow = matchMedia("(max-width: 1100px)");
    vi.spyOn(narrow, "matches", "get").mockReturnValue(true);
    vi.spyOn(globalThis, "matchMedia").mockImplementation((query) =>
      query === narrow.media ? narrow : matchMedia(query),
    );
    const isHidden = (element: HTMLElement) =>
      element.getAttribute("aria-label") === "Steps" &&
      document.querySelector('[aria-label="Selected step"]') !== null;
    // A display:none waterfall has no scroll range; happy-dom otherwise cannot model it.
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockImplementation(function height(
      this: HTMLElement,
    ) {
      return isHidden(this) ? 0 : 576;
    });
    vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockImplementation(function height(
      this: HTMLElement,
    ) {
      return isHidden(this) ? 0 : 300 * 32;
    });
    server.use(
      getTimelineMockHandler({
        items: Array.from({ length: 300 }, (_, index) =>
          step(
            `s${String(index)}`,
            index % 2 === 0 ? { ...BASH, name: `Tool ${String(index)}` } : LLM_CALL,
            {
              startSecond: index,
            },
          ),
        ),
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    fireEvent.click(screen.getByRole("button", { name: /Tools/u }));
    fireEvent.keyDown(tree, { key: "Home" });
    const inspector = screen.getByRole("region", { name: "Selected step" });
    fireEvent.keyDown(inspector, { key: "End" });
    fireEvent.click(within(inspector).getByRole("button", { name: "Previous step" }));
    fireEvent.click(within(inspector).getByRole("button", { name: "Next step" }));
    expect(within(inspector).getByText("s298")).toBeDefined();
    fireEvent.click(within(inspector).getByRole("button", { name: "Close inspector" }));
    expect(tree.scrollTop).toBeGreaterThan(100 * 32);
    // happy-dom writes scrollTop without the scroll event a browser dispatches.
    fireEvent.scroll(tree);
    const restored = await within(tree).findByRole("treeitem", { name: /Tool 298/u });
    expect(restored).toBeDefined();
    expect(within(tree).queryByRole("treeitem", { name: /Tool 0\b/u })).toBeNull();
    expect(within(tree).queryByRole("treeitem", { name: /claude/u })).toBeNull();
  },
);

test(
  "a tab's scroll boxes come back where they were left after another tab shows",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(300 * 32);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    tree.scrollTop = 480;
    fireEvent.click(screen.getByRole("tab", { name: /^Conversation/u }));
    // The panes follow the tab bar in a deferred render; the timeline's is hidden once they do.
    await waitFor(() => expect(screen.queryByRole("tree", { name: "Steps" })).toBeNull());
    // A browser drops a hidden box's scroll position; happy-dom keeps it, so the test does.
    tree.scrollTop = 0;
    fireEvent.click(await screen.findByRole("tab", { name: /^Timeline/u }));
    await waitFor(() => expect(tree.scrollTop).toBe(480));
  },
);

test(
  "Escape in the timeline search closes selection and restores tree focus",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    fireEvent.keyDown(tree, { key: "Home" });
    const search = screen.getByRole("searchbox", { name: "Find a step" });
    search.focus();
    fireEvent.keyDown(search, { key: "Escape" });
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
    expect(document.activeElement).toBe(tree);
  },
);

test.each(["error", "denied", "cancelled"] as const)(
  "a %s tool with no end cannot have a pending result",
  RENDER_TIMEOUT,
  async (status) => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          status: "unknown",
          end: null,
          last_activity_at: new Date().toISOString(),
        }),
      ),
      getTimelineMockHandler({
        items: [step("failed", BASH, { status, durationSeconds: null })],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    await waitFor(() => expect(inspector.queryByText("Loading tool content…")).toBeNull());
    expect(inspector.queryByText("Result pending")).toBeNull();
    expect(inspector.getByText("No result found")).toBeDefined();
  },
);

test("partial tool messages remain visible when a later page fails", RENDER_TIMEOUT, async () => {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
  let finishPage: (() => void) | undefined;
  const nextPage = new Promise<void>((resolve) => {
    finishPage = resolve;
  });
  server.use(
    getTimelineMockHandler({ items: [step("partial", BASH)], next_page_token: null }),
    http.get(`*${getMessagesUrl(SESSION_ID)}`, async ({ request }) => {
      if (!new URL(request.url).searchParams.has("page_token"))
        return HttpResponse.json({
          items: [toolUse("partial", "Bash", '{"command":"loaded arguments"}')],
          next_page_token: "next",
        });
      await nextPage;
      return HttpResponse.json({ title: "Next page failed", status: 503 }, { status: 503 });
    }),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
  await openFirstStep();
  const inspector = within(screen.getByRole("region", { name: "Selected step" }));
  expect(await inspector.findByText("$ loaded arguments")).toBeDefined();
  expect(
    inspector.getByText("Loading more messages; tool content may be incomplete."),
  ).toBeDefined();
  finishPage?.();
  expect((await inspector.findByRole("alert")).textContent).toContain(
    "showing messages already loaded",
  );
  expect(inspector.getByText("$ loaded arguments")).toBeDefined();
});

function sdkSession() {
  return getGetSessionMockHandler(
    sessionDetail({
      id: SESSION_ID,
      harness: "grok-build",
      entrypoint: "cursor-sdk",
      harness_version: null,
      turn_count: 2,
      llm_call_count: 0,
      tool_call_count: 0,
      models: [],
    }),
  );
}

test("SDK turns can reach the summary before the timeline", RENDER_TIMEOUT, async () => {
  server.use(sdkSession(), getTimelineMockHandler({ items: [], next_page_token: null }));
  renderPage(`/sessions/${SESSION_ID}?tab=statistics`);
  expect(await screen.findByText(/Recorded turns haven’t reached the timeline yet/u)).toBeDefined();
  expect(screen.queryByText("No turns recorded for this session")).toBeNull();
});

test(
  "a failed summary leaves turn durations visible without a cost or time split",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      http.get(`*${getGetSessionUrl(SESSION_ID)}`, () =>
        HttpResponse.json({ title: "Unavailable", status: 503 }, { status: 503 }),
      ),
      getTimelineMockHandler({
        items: [step("run", TURN, { durationSeconds: 90 })],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=statistics`);
    const table = await screen.findByRole("table", { name: "Turn duration" });
    expect(within(table).getByRole("cell", { name: "1 m 30 s" })).toBeDefined();
    expect(screen.queryByText("Between calls and turns")).toBeNull();
    expect(screen.getByRole("main").textContent).not.toContain("$0.00");
  },
);

test("a failed summary cannot hide a recorded model call", RENDER_TIMEOUT, async () => {
  server.use(
    http.get(`*${getGetSessionUrl(SESSION_ID)}`, () =>
      HttpResponse.json({ title: "Unavailable", status: 503 }, { status: 503 }),
    ),
    getTurnCostsMockHandler({ items: [], coverage: [] }),
    getTimelineMockHandler({
      items: [step("call", costing("claude-opus-4", 250_000_000), { durationSeconds: 5 })],
      next_page_token: null,
    }),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=cost`);
  const calls = await screen.findByRole("table", { name: "Most expensive calls" });
  expect(calls.textContent).toContain("$0.25");
  fireEvent.click(screen.getByRole("tab", { name: "Statistics" }));
  expect(await screen.findByRole("heading", { name: "Where the time went" })).toBeDefined();
});

test.each([0, 42])(
  "a Grok Build run shows %i output tokens without model calls",
  RENDER_TIMEOUT,
  async (output) => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      sdkSession(),
      getTimelineMockHandler({
        items: [
          step(
            "run-1",
            {
              ...TURN,
              started_by: null,
              requested_model: "grok-test",
              reported_input_tokens: 265,
              reported_output_tokens: output,
            },
            { durationSeconds: 65 },
          ),
          step(
            "run-2",
            {
              ...TURN,
              started_by: null,
              requested_model: "other-model",
              reported_output_tokens: 18,
            },
            { startSecond: 600, durationSeconds: 90, status: "cancelled" },
          ),
        ],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    fireEvent.click(await screen.findByRole("treeitem", { name: /Turn 1/u }));
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(inspector.getByText("Turn input (incl. cache)").nextElementSibling?.textContent).toBe(
      "265",
    );
    expect(inspector.getByText("Requested model").nextElementSibling?.textContent).toContain(
      "grok-test",
    );
    expect(inspector.getByText("Turn output").nextElementSibling?.textContent).toBe(String(output));
    expect(screen.getByRole("main").textContent).not.toContain("$0.00");
    fireEvent.click(screen.getByRole("button", { name: "View tokens by turn" }));
    const tokens = await screen.findByRole("table", { name: "Tokens by turn" });
    expect(within(tokens).getByRole("cell", { name: "265" })).toBeDefined();
    expect(within(tokens).getByRole("cell", { name: String(output) })).toBeDefined();
    expect(screen.getByText(/can’t estimate cost/u)).toBeDefined();
    fireEvent.click(screen.getByRole("tab", { name: "Statistics" }));
    const timings = await screen.findByRole("table", { name: "Turn duration" });
    expect(within(timings).getByRole("cell", { name: "Done" })).toBeDefined();
    expect(within(timings).getByRole("cell", { name: "1 m 05 s" })).toBeDefined();
    expect(within(timings).getByRole("cell", { name: "1 m 30 s" })).toBeDefined();
    expect(screen.queryByText("Between calls and turns")).toBeNull();
    fireEvent.click(within(timings).getByRole("button", { name: "Show turn 2 in the timeline" }));
    const selected = within(await screen.findByRole("region", { name: "Selected step" }));
    expect(await selected.findByText("other-model")).toBeDefined();
    expect(selected.getByText("Turn output").nextElementSibling?.textContent).toBe("18");
  },
);

test(
  "the only call stays inspectable without a model, end, first token, price or transcript",
  RENDER_TIMEOUT,
  async () => {
    const call = {
      ...LLM_CALL,
      requested_model: null,
      served_model: null,
      ttft_ms: null,
      stop_reason: null,
      cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 0, unknown: 0 },
      unpriced_line_count: 1,
    };
    server.use(
      getGetSessionMockHandler(sessionDetail({ id: SESSION_ID, models: [], end: null })),
      getTimelineMockHandler({
        items: [step("only", call, { durationSeconds: null, status: "unknown" })],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=flame`);
    fireEvent.click(await screen.findByRole("button", { name: "Model call, no end recorded" }));
    const inspector = within(await screen.findByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText("No response messages found")).toBeDefined();
    expect(await inspector.findByText(/Claude Code didn't record this request/u)).toBeDefined();
    for (const label of [
      "Requested model",
      "Served model",
      "First token",
      "Reported cost",
      "Stop reason",
    ]) {
      expect(inspector.getByText(label).nextElementSibling?.textContent).toBe(NO_VALUE);
    }
    expect(inspector.getByText(/Leaves out 1 unpriced call line/u)).toBeDefined();
    expect(inspector.getByText("Uncached input")).toBeDefined();
  },
);

test.each([
  { durationMs: null, label: "no duration recorded" },
  { durationMs: 0, label: "0 ms" },
  { durationMs: 300, label: "300 ms" },
])(
  "a completed call stays a point labelled $label in a live session",
  RENDER_TIMEOUT,
  async ({ durationMs, label }) => {
    const call = {
      ...LLM_CALL,
      requested_model: null,
      served_model: null,
      ttft_ms: null,
      duration_ms: durationMs,
    };
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          status: "unknown",
          end: null,
          last_activity_at: new Date().toISOString(),
        }),
      ),
      getTimelineMockHandler({
        items: [step("rollout", call, { durationSeconds: 0 })],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=flame`);
    const point = await screen.findByRole("button", { name: `Model call, ${label}` });
    fireEvent.click(point);
    const inspector = within(await screen.findByRole("region", { name: "Selected step" }));
    expect(inspector.getByText("Completed")).toBeDefined();
    expect(inspector.getByText("Duration").nextElementSibling?.textContent).toBe(label);
    const zoom = within(screen.getByRole("navigation", { name: "Flame graph zoom" }));
    expect(zoom.getAllByRole("button")).toHaveLength(1);
  },
);

test(
  "a model inspector keeps its buckets and shows no nearby message as its content",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      getMessagesMockHandler(
        messagePage([message("nearby", "assistant", blocks(text("unrelated nearby reply")))]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(inspector.getByText("Uncached input")).toBeDefined();
    expect(inspector.getByText("Tool use")).toBeDefined();
    expect(await inspector.findByText("No response messages found")).toBeDefined();
    expect(inspector.queryByText("unrelated nearby reply")).toBeNull();
  },
);

test(
  "a model inspector says its response may be incomplete until every message page is read",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    let finishPage: (() => void) | undefined;
    const nextPage = new Promise<void>((resolve) => {
      finishPage = resolve;
    });
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      http.get(`*${getMessagesUrl(SESSION_ID)}`, async ({ request }) => {
        if (!new URL(request.url).searchParams.has("page_token"))
          return HttpResponse.json({ items: [], next_page_token: "next" });
        await nextPage;
        return HttpResponse.json(messagePage([]));
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(
      await inspector.findByText("Loading more messages; the response may be incomplete."),
    ).toBeDefined();
    expect(inspector.queryByText("No response messages found")).toBeNull();
    finishPage?.();
    expect(await inspector.findByText("No response messages found")).toBeDefined();
    expect(
      inspector.queryByText("Loading more messages; the response may be incomplete."),
    ).toBeNull();
  },
);

test(
  "a model inspector shows the response already loaded while later message pages load",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    let finishPage: (() => void) | undefined;
    const nextPage = new Promise<void>((resolve) => {
      finishPage = resolve;
    });
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      http.get(`*${getMessagesUrl(SESSION_ID)}`, async ({ request }) => {
        if (!new URL(request.url).searchParams.has("page_token"))
          return HttpResponse.json({
            items: [
              message("reply", "assistant", blocks(text("First page reply.")), {
                llmCallId: "model",
              }),
            ],
            next_page_token: "next",
          });
        await nextPage;
        return HttpResponse.json(messagePage([]));
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText("First page reply.")).toBeDefined();
    expect(
      inspector.getByText("Loading more messages; the response may be incomplete."),
    ).toBeDefined();
    finishPage?.();
    await waitFor(() =>
      expect(
        inspector.queryByText("Loading more messages; the response may be incomplete."),
      ).toBeNull(),
    );
    expect(inspector.getByText("First page reply.")).toBeDefined();
  },
);

test(
  "a model inspector shows the messages that name its call, and only those",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      getMessagesMockHandler(
        messagePage([
          // Another call's response, beside this call's.
          message("nearby", "assistant", blocks(text("unrelated nearby reply")), {
            llmCallId: "other-call",
          }),
          message(
            "reply",
            "assistant",
            blocks(text("Reading the parser."), {
              type: "tool_use",
              name: "Read",
              tool_call_id: "toolu_1",
              input: "{}",
            }),
            { llmCallId: "model" },
          ),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText("Reading the parser.")).toBeDefined();
    expect(inspector.getByText("Called Read")).toBeDefined();
    expect(inspector.queryByText("unrelated nearby reply")).toBeNull();
  },
);

test(
  "a model inspector names a response's tool calls as the conversation does",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const mcp: typeof BASH = {
      ...BASH,
      name: "mcp__github__create_issue",
      tool_kind: "mcp",
      category: "other",
      server: "github",
      exit_code: null,
      shell_stages: [],
    };
    const call = (toolCallId: string, name: string) =>
      ({ type: "tool_use", name, tool_call_id: toolCallId, input: "{}" }) as const;
    server.use(
      getTimelineMockHandler({
        items: [step("model", LLM_CALL), step("issue", mcp, { startSecond: 1 })],
        next_page_token: null,
      }),
      getMessagesMockHandler(
        messagePage([
          message("reply", "assistant", blocks(call("issue", mcp.name), call("unknown", "Glob")), {
            llmCallId: "model",
          }),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText("Called github create_issue")).toBeDefined();
    // A call no loaded step names keeps the name the model sent.
    expect(inspector.getByText("Called Glob")).toBeDefined();
  },
);

test(
  "a model inspector shows a response whose content isn't stored yet as not stored",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      getMessagesMockHandler(
        messagePage([message("reply", "assistant", { kind: "unstored" }, { llmCallId: "model" })]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText("Content not stored yet")).toBeDefined();
    expect(inspector.queryByText("No response messages found")).toBeNull();
  },
);

test("a Codex model inspector says Codex names no call's messages", RENDER_TIMEOUT, async () => {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
  server.use(
    getGetSessionMockHandler(sessionDetail({ id: SESSION_ID, harness: "codex" })),
    getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
  await openFirstStep();
  const inspector = within(screen.getByRole("region", { name: "Selected step" }));
  expect(
    await inspector.findByText("Codex doesn't record which messages a call wrote"),
  ).toBeDefined();
});

test(
  "a model inspector claims no missing response while its session's harness is unknown",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      http.get(`*${getGetSessionUrl(SESSION_ID)}`, () =>
        HttpResponse.json({ title: "Unavailable", status: 503 }, { status: 503 }),
      ),
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    await waitFor(() => expect(inspector.queryByText("Loading the response…")).toBeNull());
    expect(inspector.queryByText("No response messages found")).toBeNull();
    expect(inspector.queryByText("Codex doesn't record which messages a call wrote")).toBeNull();
  },
);

/** Message `index` of a request, a transcript line of the user's whose text names its index. */
function sentItem(index: number): RequestItem {
  return {
    kind: "transcript",
    index,
    role: "user",
    messages: [
      message(`sent-${String(index)}`, "user", blocks(text(`sent message ${String(index)}`))),
    ],
  };
}

/**
 * The model call's request, recorded with `items` (each at its own index) and its own messages
 * from `ownFrom`, paged as the API pages it: from `start` (0 when absent), `limit` messages, with
 * the head of shape, settings and withheld fields on the page that starts at 0 alone. Each read's
 * `start` goes to `onRead`, null when the read names none.
 */
function recordedRequestHandler({
  items,
  ownFrom,
  shape = null,
  settings = null,
  withheld = [],
  onRead = () => undefined,
}: {
  items: readonly RequestItem[];
  ownFrom: number;
  shape?: RequestShape | null;
  settings?: RequestSettings | null;
  withheld?: string[];
  onRead?: (start: string | null) => void;
}) {
  return getCallRequestMockHandler(({ request }) => {
    const { searchParams } = new URL(request.url);
    onRead(searchParams.get("start"));
    const start = Number(searchParams.get("start") ?? "0");
    const end = Math.min(start + Number(searchParams.get("limit") ?? "50"), items.length);
    const messages = {
      status: "recorded" as const,
      total: items.length,
      own_from: ownFrom,
      items: items.slice(start, end),
      next_start: end < items.length ? end : null,
    };
    return start === 0 ? { ...messages, head: { shape, settings, withheld } } : messages;
  });
}

test(
  "a Claude Code model inspector shows the call's own messages and opens the earlier ones a page at a time, in order",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const starts: Array<string | null> = [];
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      recordedRequestHandler({
        items: Array.from({ length: 63 }, (_, index) => sentItem(index)),
        ownFrom: 60,
        onRead: (start) => starts.push(start),
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText("sent message 62")).toBeDefined();
    expect(inspector.getByText("sent message 60")).toBeDefined();
    expect(inspector.queryByText("sent message 59")).toBeNull();
    // The earlier messages are read only once their line opens.
    expect(starts).not.toContain("0");

    openDetails(inspector.getByText("60 earlier messages, as sent"));
    expect(await inspector.findByText("50 of 60 messages shown")).toBeDefined();
    fireEvent.click(inspector.getByRole("button", { name: "Load more" }));
    await waitFor(() => expect(inspector.queryByRole("button", { name: "Load more" })).toBeNull());
    // The pages, earlier then own, are the whole request: every index once, in order.
    expect(
      inspector.getAllByText(/^sent message \d+$/u).map((element) => element.textContent),
    ).toEqual(Array.from({ length: 63 }, (_, index) => `sent message ${String(index)}`));
  },
);

test(
  "a recorded request formats what the model said before and leaves the user's messages as sent",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const revision = { normalizer_version: 11, content_hash: "9" };
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      recordedRequestHandler({
        items: [
          {
            kind: "blob",
            index: 0,
            role: "user",
            part_id: "part-1",
            blocks: [text("sent **as typed**")],
            revision,
          },
          {
            kind: "transcript",
            index: 1,
            role: "assistant",
            messages: [message("said", "assistant", blocks(text("said **earlier**")))],
          },
          {
            kind: "blob",
            index: 2,
            role: "assistant",
            part_id: "part-2",
            blocks: [text("said **again**")],
            revision,
          },
        ],
        ownFrom: 0,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText("sent **as typed**")).toBeDefined();
    expect(inspector.getByText("earlier").tagName).toBe("STRONG");
    expect(inspector.getByText("again").tagName).toBe("STRONG");
  },
);

/** A recorded request with a blob holding a secret and the shape, settings and withheld fields. */
function headedRequestHandler(items: readonly RequestItem[]) {
  return recordedRequestHandler({
    items,
    ownFrom: 0,
    shape: {
      part_id: "shape-1",
      revision: CONTENT_REVISION,
      system: JSON.stringify([
        { type: "text", text: "You are a synthetic agent. Key [secret:generic-api-key:0]." },
      ]),
      tools: JSON.stringify([
        { name: "Read", input_schema: {} },
        { name: "Bash", input_schema: {} },
      ]),
    },
    settings: {
      attempt_id: "attempt-1",
      revision: CONTENT_REVISION,
      params: JSON.stringify({ model: "claude-opus-4", api_key: "[secret:generic-api-key:0]" }),
      cache_control: null,
    },
    withheld: ["thinking"],
  });
}

/** A blob message at index 0 holding one secret, as the reveal tests read it. */
const SECRET_BLOB: RequestItem = {
  kind: "blob",
  index: 0,
  role: "user",
  part_id: "part-1",
  blocks: [text("key=[secret:generic-api-key:0]")],
  revision: { normalizer_version: 11, content_hash: "9" },
};

test(
  "a recorded request folds its system prompt, tools and settings until each opens",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      headedRequestHandler([SECRET_BLOB]),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText("System prompt")).toBeDefined();

    // Each fold shows only its label until it opens.
    expect(inspector.queryByText(/You are a synthetic agent/u)).toBeNull();
    openDetails(inspector.getByText("System prompt"));
    expect(
      inspector.getByText("You are a synthetic agent. Key [secret:generic-api-key:0]."),
    ).toBeDefined();
    expect(inspector.queryByText("Bash")).toBeNull();
    openDetails(inspector.getByText("2 tools"));
    expect(inspector.getByText("Read")).toBeDefined();
    expect(inspector.getByText("Bash")).toBeDefined();
    expect(inspector.queryByText(/"model": "claude-opus-4"/u)).toBeNull();
    openDetails(inspector.getByText("Settings"));
    expect(inspector.getByText(/"model": "claude-opus-4"/u)).toBeDefined();
  },
);

test(
  "a recorded request says why each part it can't show is missing: its withheld fields and each message no record holds",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      headedRequestHandler([
        SECRET_BLOB,
        { kind: "unresolved", index: 1, hash: "f".repeat(64), reason: "not_found" },
        { kind: "unresolved", index: 2, hash: "e".repeat(64), reason: "pending" },
        { kind: "unnamed", index: 3 },
      ]),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    // The unresolved message of index 1 and the unnamed one of index 3.
    expect(
      await inspector.findAllByText("Message not found in the session's records"),
    ).toHaveLength(2);
    expect(inspector.getByText("Not linked to the session's records yet")).toBeDefined();
    expect(inspector.getByText("Left out of Claude Code's record: thinking")).toBeDefined();
  },
);

test(
  "a recorded request reveals the shape's, a blob's and the settings' secrets at their revisions",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const secretsRead = vi.fn();
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      headedRequestHandler([SECRET_BLOB]),
      getRevealSecretsMockHandler(({ request, params }) => {
        const { searchParams } = new URL(request.url);
        secretsRead(
          params.source,
          params.id,
          searchParams.get("normalizer_version"),
          searchParams.get("content_hash"),
        );
        return { secrets: ["tok-synthetic-value"] };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    openDetails(await inspector.findByText("System prompt"));
    fireEvent.click(inspector.getByRole("button", { name: "Reveal 1 secret" }));
    expect(
      await inspector.findByText("You are a synthetic agent. Key tok-synthetic-value."),
    ).toBeDefined();
    fireEvent.click(inspector.getByRole("button", { name: "Reveal the generic-api-key secret" }));
    await waitFor(() => {
      expect(inspector.getByText(/^key=/u).textContent).toBe("key=tok-synthetic-value");
    });
    openDetails(inspector.getByText("Settings"));
    fireEvent.click(inspector.getByRole("button", { name: "Reveal 1 secret" }));
    await waitFor(() => expect(secretsRead).toHaveBeenCalledTimes(3));
    // The requests are the behaviour: each secret leaves the server for the row shown, at its
    // revision.
    expect(secretsRead.mock.calls).toEqual([
      [
        "request_part",
        "shape-1",
        String(CONTENT_REVISION.normalizer_version),
        CONTENT_REVISION.content_hash,
      ],
      ["request_part", "part-1", "11", "9"],
      [
        "request_settings",
        "attempt-1",
        String(CONTENT_REVISION.normalizer_version),
        CONTENT_REVISION.content_hash,
      ],
    ]);
  },
);

/** The answer of a read the server failed. */
function internalError() {
  return HttpResponse.json(
    { type: "/problems/internal", title: "Internal error", status: 500, detail: null },
    { status: 500 },
  );
}

test(
  "a model inspector whose request read fails says so and reads it again on Retry",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      http.get(`*${getCallRequestUrl(SESSION_ID, "model")}`, internalError, { once: true }),
      recordedRequestHandler({ items: [sentItem(0)], ownFrom: 0 }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    const alert = await inspector.findByRole("alert");
    expect(alert.textContent).toContain("What the call sent failed to load.");
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await inspector.findByText("sent message 0")).toBeDefined();
    expect(inspector.queryByRole("alert")).toBeNull();
  },
);

test(
  "a failed later page of a request's messages keeps the loaded ones, and Retry reads that page",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const starts: Array<string | null> = [];
    let hasFailed = false;
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      http.get(`*${getCallRequestUrl(SESSION_ID, "model")}`, ({ request }) => {
        if (hasFailed || new URL(request.url).searchParams.get("start") !== "50") return undefined;
        hasFailed = true;
        return internalError();
      }),
      recordedRequestHandler({
        items: Array.from({ length: 63 }, (_, index) => sentItem(index)),
        ownFrom: 60,
        onRead: (start) => starts.push(start),
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    openDetails(await inspector.findByText("60 earlier messages, as sent"));
    expect(await inspector.findByText("50 of 60 messages shown")).toBeDefined();
    fireEvent.click(inspector.getByRole("button", { name: "Load more" }));

    const alert = await inspector.findByRole("alert");
    expect(alert.textContent).toContain(
      "Messages failed to load; showing messages already loaded.",
    );
    expect(inspector.getByText("sent message 49")).toBeDefined();
    const before = starts.length;
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await inspector.findByText("sent message 59")).toBeDefined();
    // The retry reads the page that failed, from where the shown messages end.
    expect(starts.slice(before)).toEqual(["50"]);
  },
);

test.each([
  {
    reason: "no_record",
    expected: "Claude Code didn't record this request: this Claude Code version writes none",
  },
  {
    reason: "not_written",
    expected: "Claude Code didn't record this request: Claude Code refused to write it",
  },
] as const)(
  "a model inspector says why Claude Code didn't record a request ($reason)",
  RENDER_TIMEOUT,
  async ({ reason, expected }) => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
      getCallRequestMockHandler({ status: "not_recorded", reason }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText(expected)).toBeDefined();
  },
);

test("a Codex model inspector says Codex records no request content", RENDER_TIMEOUT, async () => {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
  server.use(
    getGetSessionMockHandler(sessionDetail({ id: SESSION_ID, harness: "codex" })),
    getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
  await openFirstStep();
  const inspector = within(screen.getByRole("region", { name: "Selected step" }));
  expect(await inspector.findByText("Codex records no request content")).toBeDefined();
  expect(inspector.queryByText(/didn't record this request/u)).toBeNull();
});

test(
  "a model inspector claims no missing request while its session's harness is unknown",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      http.get(`*${getGetSessionUrl(SESSION_ID)}`, () =>
        HttpResponse.json({ title: "Unavailable", status: 503 }, { status: 503 }),
      ),
      getTimelineMockHandler({ items: [step("model", LLM_CALL)], next_page_token: null }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    expect(await inspector.findByText("Sent")).toBeDefined();
    await waitPastAnyRead();
    expect(inspector.queryByText(/didn't record this request/u)).toBeNull();
    expect(inspector.queryByText(/records no request content/u)).toBeNull();
  },
);

test(
  "a withheld prompt shows as withheld, naming the harness, its length and the setting, never content",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getMessagesMockHandler(
        messagePage([
          message(
            "m1",
            "user",
            { kind: "withheld", harness: "codex", setting: "log_user_prompt", length: 2140 },
            { turnId: "t1" },
          ),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    const note = await screen.findByRole("note");
    expect(note.textContent).toBe(
      "Codex didn't send this prompt (2,140 characters); set log_user_prompt",
    );
    // No message body renders for the turn: the placeholder is all it holds.
    const turn = screen.getByRole("region", { name: "Turn 1" });
    expect(within(turn).queryAllByRole("article")).toHaveLength(0);
  },
);

test(
  "a masked secret shows its rule and reveals its value only once clicked",
  RENDER_TIMEOUT,
  async () => {
    const secretsRead = vi.fn();
    server.use(
      getMessagesMockHandler(
        messagePage([
          message(
            "m1",
            "user",
            {
              kind: "blocks",
              blocks: [text("export KEY=[secret:generic-api-key:0] now")],
              revision: { normalizer_version: 2, content_hash: "7" },
            },
            { turnId: "t1" },
          ),
        ]),
      ),
      getRevealSecretsMockHandler(({ request, params }) => {
        const { searchParams } = new URL(request.url);
        secretsRead(
          params.sessionId,
          params.source,
          params.id,
          searchParams.get("normalizer_version"),
          searchParams.get("content_hash"),
        );
        return { secrets: ["tok-synthetic-value"] };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    const reveal = await screen.findByRole("button", { name: "Reveal the generic-api-key secret" });
    const prompt = screen.getByRole("article", { name: "You" });
    expect(prompt.textContent).toContain("export KEY=generic-api-key now");
    expect(secretsRead).not.toHaveBeenCalled();

    fireEvent.click(reveal);
    await waitFor(() => {
      expect(prompt.textContent).toContain("export KEY=tok-synthetic-value now");
    });
    // The request is the behaviour: a secret leaves the server only for the message clicked, at
    // the revision shown.
    expect(secretsRead.mock.calls).toEqual([[SESSION_ID, "message", "m1", "2", "7"]]);
  },
);

test(
  "a tool result's masked secrets reveal in place, and a quoted placeholder stays text",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getMessagesMockHandler(
        messagePage([
          toolResult(null, "token=[secret:github-pat:0] and [secret:quoted-rule:7]"),
          message("m2", "user", blocks(text("the placeholder reads [secret:quoted-rule:3]")), {
            turnId: "t1",
          }),
        ]),
      ),
      getRevealSecretsMockHandler(({ params }) => ({
        secrets: params.id === "result-null" ? ["tok-synthetic-value"] : [],
      })),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    openDetails(await screen.findByText("A result not matched to a stored tool call"));
    fireEvent.click(screen.getByRole("button", { name: "Reveal 2 secrets" }));
    expect(
      await screen.findByText("token=tok-synthetic-value and [secret:quoted-rule:7]"),
    ).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Reveal the quoted-rule secret" }));
    const quoting = screen.getByRole("article", { name: "You" });
    await waitFor(() => {
      expect(quoting.textContent).toContain("the placeholder reads [secret:quoted-rule:3]");
    });
  },
);

test(
  "a matched call's input reveals its message's secrets JSON-escaped, and its stored result the result row's as text",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getMessagesMockHandler(
        messagePage([
          toolUse("c1", "Bash", '{"command":"curl -u [secret:test-rule:0]"}'),
          toolResult("c1", {
            kind: "stored",
            row_id: "c1",
            text: "logged in as [secret:test-rule:0]",
            revision: RESULT_REVISION,
          }),
        ]),
      ),
      // Each row numbers its own secrets from 0, so a wrong row or revision would show the
      // other's: the input's are its message's, the stored result's the call's result row's.
      getRevealSecretsMockHandler(({ request, params }) => {
        const rows = new Map([
          [
            "message/use-c1",
            { revision: CONTENT_REVISION, secret: String.raw`C:\tok-in-the-call` },
          ],
          [
            "tool_result/c1",
            { revision: RESULT_REVISION, secret: String.raw`C:\tok-in-the-result` },
          ],
        ]);
        const row = rows.get(`${params.source}/${params.id}`);
        const { searchParams } = new URL(request.url);
        const isShown =
          row !== undefined &&
          searchParams.get("normalizer_version") === String(row.revision.normalizer_version) &&
          searchParams.get("content_hash") === row.revision.content_hash;
        return { secrets: [isShown ? row.secret : "tok-from-the-wrong-row"] };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    openDetails(await screen.findByText("Bash"));
    for (const reveal of screen.getAllByRole("button", { name: "Reveal 1 secret" })) {
      fireEvent.click(reveal);
    }
    // The input shows as JSON, which escapes the value's backslash; the result as its text.
    expect(await screen.findByText(/curl -u C:\\\\tok-in-the-call/u)).toBeDefined();
    expect(await screen.findByText(String.raw`logged in as C:\tok-in-the-result`)).toBeDefined();
  },
);

test(
  "the inspector reveals a stored result's secrets from its result row, not its message",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getTimelineMockHandler({ items: [step("c1", BASH)], next_page_token: null }),
      getMessagesMockHandler(
        messagePage([
          toolResult("c1", {
            kind: "stored",
            row_id: "c1",
            text: "logged in as [secret:test-rule:0]",
            revision: RESULT_REVISION,
          }),
        ]),
      ),
      // A reveal from any other row or revision, the message's included, serves the wrong secret.
      getRevealSecretsMockHandler(({ request, params }) => {
        const { searchParams } = new URL(request.url);
        const isResultRow =
          params.source === "tool_result" &&
          params.id === "c1" &&
          searchParams.get("normalizer_version") === String(RESULT_REVISION.normalizer_version) &&
          searchParams.get("content_hash") === RESULT_REVISION.content_hash;
        return { secrets: [isResultRow ? "tok-in-the-result" : "tok-from-the-wrong-row"] };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await openFirstStep();
    const inspector = within(screen.getByRole("region", { name: "Selected step" }));
    fireEvent.click(await inspector.findByRole("button", { name: "Reveal 1 secret" }));
    expect(await inspector.findByText("logged in as tok-in-the-result")).toBeDefined();
  },
);

test.each([
  ["", "100", "1000"],
  ["conversation", "100", "1000"],
  ["timeline", "1000", "100"],
  ["flame", "1000", "100"],
  ["tail", "1000", "1000"],
  ["statistics", "1000", "1000"],
] as const)(
  "opening the session with tab '%s' requests a short page only for a list it can preview",
  async (tab, messageLimit, stepLimit) => {
    const messages: Array<string | null> = [];
    const steps: Array<string | null> = [];
    server.use(
      getMessagesMockHandler(({ request }) => {
        messages.push(new URL(request.url).searchParams.get("limit"));
        return messagePage([]);
      }),
      getTimelineMockHandler(({ request }) => {
        steps.push(new URL(request.url).searchParams.get("limit"));
        return { items: TURNS, next_page_token: null };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}${tab === "" ? "" : `?tab=${tab}`}`);
    await waitFor(() => {
      expect(messages).toEqual([messageLimit]);
      expect(steps).toEqual([stepLimit]);
    });
  },
);

test(
  "a 2,000-step timeline reads every page and draws only the rows in view",
  RENDER_TIMEOUT,
  async () => {
    const steps = Array.from({ length: 2000 }, (_, index) =>
      step(`s${String(index)}`, BASH, { startSecond: index }),
    );
    const pages = new Map<string | null, TimelinePage>([
      [null, { items: steps.slice(0, 100), next_page_token: "middle" }],
      ["middle", { items: steps.slice(100, 1100), next_page_token: "last" }],
      ["last", { items: steps.slice(1100), next_page_token: null }],
    ]);
    const limits: Array<string | null> = [];
    server.use(
      getTimelineMockHandler(({ request }): TimelinePage => {
        const params = new URL(request.url).searchParams;
        limits.push(params.get("limit"));
        const pageToken = params.get("page_token");
        const page = pages.get(pageToken);
        if (page === undefined) throw new Error(`cannot answer page ${String(pageToken)}`);
        return page;
      }),
    );
    // happy-dom lays nothing out, so the steps' scroll box gets the 576px height a browser gives it.
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    expect(await screen.findByText(overviewLine(/^2,000 spans over/u))).toBeDefined();
    expect(limits).toEqual(["100", "1000", "1000"]);
    const rows = await screen.findAllByRole("treeitem");
    expect(rows.length).toBeGreaterThan(0);
    expect(rows.length).toBeLessThan(100);
  },
);

test(
  "side-chain messages stay off the conversation, which shows the main thread in order",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getMessagesMockHandler(
        messagePage([
          message("m1", "user", blocks(text("First prompt")), { turnId: "t1" }),
          message("s1", "user", blocks(text("Side prompt")), { turnId: "t1", isSidechain: true }),
          message("m2", "assistant", blocks(text("First reply")), { turnId: "t1" }),
          message("s2", "assistant", blocks(text("Side reply")), {
            turnId: "t1",
            isSidechain: true,
          }),
          message("m3", "user", blocks(text("Second prompt")), { turnId: "t2" }),
          message("m4", "assistant", blocks(text("Second reply")), { turnId: "t2" }),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    expect(await screen.findByText("Second reply")).toBeDefined();
    const shown = screen.getAllByRole("article").map((article) => article.textContent);
    expect(shown.map((content) => /(First|Second) (prompt|reply)/u.exec(content)?.[0])).toEqual([
      "First prompt",
      "First reply",
      "Second prompt",
      "Second reply",
    ]);
    expect(screen.queryByText("Side prompt")).toBeNull();
    expect(screen.queryByText("Side reply")).toBeNull();
    expect(
      screen.getByRole("button", {
        name: "2 side-chain messages aren't shown; the transcript holds the main agent's messages.",
      }),
    ).toBeDefined();
  },
);

test(
  "the conversation draws its first page before the next answers, then appends each page in order",
  RENDER_TIMEOUT,
  async () => {
    const pages = new Map<string | null, MessagePage>([
      [
        null,
        {
          items: [message("m1", "user", blocks(text("First page")), { turnId: "t1" })],
          next_page_token: "page-2",
        },
      ],
      [
        "page-2",
        {
          items: [message("m2", "assistant", blocks(text("Second page")), { turnId: "t1" })],
          next_page_token: "page-3",
        },
      ],
      [
        "page-3",
        messagePage([message("m3", "user", blocks(text("Third page")), { turnId: "t2" })]),
      ],
    ]);
    const secondPage = holdAnswer();
    const limits: Array<string | null> = [];
    server.use(
      getMessagesMockHandler(async ({ request }) => {
        const params = new URL(request.url).searchParams;
        limits.push(params.get("limit"));
        const pageToken = params.get("page_token");
        if (pageToken === "page-2") await secondPage.held;
        const page = pages.get(pageToken);
        if (page === undefined) throw new Error(`cannot answer page ${String(pageToken)}`);
        return page;
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    expect(await screen.findByText("First page")).toBeDefined();
    expect(screen.queryByText("Second page")).toBeNull();
    expect(screen.getByRole("button", { name: STILL_LOADING_TRANSCRIPT })).toBeDefined();

    secondPage.release();
    expect(await screen.findByText("Third page")).toBeDefined();
    const shown = screen
      .getAllByRole("article")
      .map((article) => /(First|Second|Third) page/u.exec(article.textContent)?.[0]);
    expect(shown).toEqual(["First page", "Second page", "Third page"]);
    expect(limits).toEqual(["100", "1000", "1000"]);
    expect(screen.queryByRole("button", { name: /still loading/u })).toBeNull();
  },
);

test(
  "the timeline draws its first page of steps while the next is still loading",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getTimelineMockHandler(async ({ request }): Promise<TimelinePage> => {
        if (new URL(request.url).searchParams.get("page_token") === "page-2") {
          await delay("infinite");
        }
        return { items: TURNS, next_page_token: "page-2" };
      }),
    );
    // happy-dom lays nothing out, so the steps' scroll box gets the 576px height a browser gives it.
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    expect(
      await screen.findByRole("button", {
        name: /^3 steps over .* so far; the rest are still loading, so the trace is partial\.$/u,
      }),
    ).toBeDefined();
    expect((await screen.findAllByRole("treeitem")).length).toBeGreaterThan(0);
  },
);

test(
  "a link to a turn on a later page lands on it once that page loads, and only once",
  RENDER_TIMEOUT,
  async () => {
    const secondPage = holdAnswer();
    const thirdPage = holdAnswer();
    server.use(
      getMessagesMockHandler(async ({ request }) => {
        const pageToken = new URL(request.url).searchParams.get("page_token");
        if (pageToken === "page-2") {
          await secondPage.held;
          return {
            items: [message("m9", "user", blocks(text("Later prompt")), { turnId: "t3" })],
            next_page_token: "page-3",
          };
        }
        if (pageToken === "page-3") {
          await thirdPage.held;
          return messagePage([
            message("m10", "assistant", blocks(text("Last reply")), { turnId: "t3" }),
          ]);
        }
        return {
          items: [message("m1", "user", blocks(text("First prompt")), { turnId: "t1" })],
          next_page_token: "page-2",
        };
      }),
    );
    const scrolledTo: string[] = [];
    vi.spyOn(HTMLElement.prototype, "scrollIntoView").mockImplementation(function scroll(
      this: HTMLElement,
    ) {
      scrolledTo.push(this.id);
    });
    renderPage(`/sessions/${SESSION_ID}?tab=conversation#turn-m9`);

    await screen.findByText("First prompt");
    expect(scrolledTo).toEqual([]);
    secondPage.release();
    await screen.findByText("Later prompt");
    await waitFor(() => {
      expect(scrolledTo).toEqual(["turn-m9"]);
    });

    // A page that lands after the turn leaves the reader where they are.
    thirdPage.release();
    await screen.findByText("Last reply");
    expect(scrolledTo).toEqual(["turn-m9"]);
  },
);

test(
  "the statistics wait for every page of the timeline before drawing its figures",
  RENDER_TIMEOUT,
  async () => {
    const secondPage = holdAnswer();
    let isSecondPageAsked = false;
    server.use(
      getTimelineMockHandler(async ({ request }): Promise<TimelinePage> => {
        if (new URL(request.url).searchParams.get("page_token") !== "page-2") {
          return { items: TURNS.slice(0, 1), next_page_token: "page-2" };
        }
        isSecondPageAsked = true;
        await secondPage.held;
        return { items: TURNS.slice(1), next_page_token: null };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=statistics`);

    await waitFor(() => {
      expect(isSecondPageAsked).toBe(true);
    });
    expect(screen.queryByText("Turn 1")).toBeNull();
    expect(screen.queryByText(/^the main agent's \d/u)).toBeNull();
    expect(screen.getByText("Loading Where the time went")).toBeDefined();
    expect(screen.getByText("Loading Turn by turn")).toBeDefined();

    secondPage.release();
    expect(await screen.findByText("Turn 3")).toBeDefined();
    expect(screen.getByText("Turn 1")).toBeDefined();
    expect(screen.getByText("the main agent's 2 m 30 s")).toBeDefined();
  },
);

/** Answers `url`'s first page with `firstPage`, and the page after it with a 404. */
function failSecondPage(url: string, firstPage: TimelinePage | MessagePage) {
  server.use(
    http.get(`*${url}`, ({ request }) =>
      new URL(request.url).searchParams.get("page_token") === "page-2"
        ? new HttpResponse("no such page", { status: 404 })
        : HttpResponse.json(firstPage),
    ),
  );
}

test(
  "a missing timeline page leaves the transcript and the link to the turn, without partial totals",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    failSecondPage(getTimelineUrl(SESSION_ID), {
      items: [step("turn", TURN, { durationSeconds: null })],
      next_page_token: "page-2",
    });
    server.use(
      getMessagesMockHandler(
        messagePage([
          message("prompt", "user", blocks(text("Keep this prompt")), { turnId: "turn" }),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}`);
    const transcript = within(
      await screen.findByRole("region", { name: "Conversation transcript" }),
    );
    const link = await transcript.findByRole("button", { name: "Show turn 1 in the timeline" });
    expect(transcript.getByText("Keep this prompt")).toBeDefined();
    expect(transcript.queryByText("0 model calls")).toBeNull();
    expect(transcript.queryByText(/\$0\.00/u)).toBeNull();
    fireEvent.click(link);
    expect(await screen.findByRole("button", { name: /^Couldn't refresh: /u })).toBeDefined();
    expect(await screen.findByRole("region", { name: "Selected step" })).toBeDefined();
  },
);

test(
  "a timeline page that fails shows the statistics' error without the figures of the pages before it",
  RENDER_TIMEOUT,
  async () => {
    failSecondPage(getTimelineUrl(SESSION_ID), {
      items: TURNS.slice(0, 1),
      next_page_token: "page-2",
    });
    renderPage(`/sessions/${SESSION_ID}?tab=statistics`);

    const alerts = await screen.findAllByRole("alert");
    expect(alerts.map((alert) => alert.textContent)).toContainEqual(
      expect.stringContaining("Something went wrong."),
    );
    expect(screen.queryByText(/Showing data from/u)).toBeNull();
    expect(screen.queryByText("Turn 1")).toBeNull();
    expect(screen.queryByText(/^the main agent's \d/u)).toBeNull();
    expect(screen.queryByText(/ grouped by /u)).toBeNull();
  },
);

test.each([
  {
    list: "timeline",
    path: "?tab=timeline",
    url: getTimelineUrl(SESSION_ID),
    firstPage: { items: TURNS, next_page_token: "page-2" },
    shown: overviewLine(/^3 spans over/u),
  },
  {
    list: "conversation",
    path: "?tab=conversation",
    url: getMessagesUrl(SESSION_ID),
    firstPage: {
      items: [message("m1", "user", blocks(text("First prompt")), { turnId: "t1" })],
      next_page_token: "page-2",
    },
    // The conversation no longer counts turns over the transcript; its first page stays shown.
    shown: "First prompt",
  },
])(
  "a $list whose later page fails stops saying more is loading",
  RENDER_TIMEOUT,
  async ({ path, url, firstPage, shown }) => {
    failSecondPage(url, firstPage);
    renderPage(`/sessions/${SESSION_ID}${path}`);

    // The failure is a caveat on the rows already shown: a warning by the panel's title.
    expect(await screen.findByRole("button", { name: /^Couldn't refresh: /u })).toBeDefined();
    expect(screen.getByText(shown)).toBeDefined();
    expect(screen.queryByRole("button", { name: /still loading/u })).toBeNull();
  },
);

test("a conversation that fails to load says so and retries", RENDER_TIMEOUT, async () => {
  let reads = 0;
  server.use(
    http.get(`*${getMessagesUrl(SESSION_ID)}`, () => {
      reads += 1;
      return reads === 1
        ? new HttpResponse("upstream failed", { status: 500 })
        : HttpResponse.json(
            messagePage([message("m", "user", blocks(text("Run it")), { turnId: "t1" })]),
          );
    }),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("Something went wrong.");
  fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
  expect(await screen.findByText("Run it")).toBeDefined();
});

test("each opened tab controls its panel, which the tab names", RENDER_TIMEOUT, async () => {
  renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

  const conversation = await screen.findByRole("tab", { name: /^Conversation/u });
  const panel = screen.getByRole("tabpanel", { name: /^Conversation/u });
  expect(conversation.getAttribute("aria-controls")).toBe(panel.id);
  // A tab never opened has no panel yet, so it names none.
  expect(screen.getByRole("tab", { name: /^Tree/u }).hasAttribute("aria-controls")).toBe(false);
});

test("a session without messages says so", RENDER_TIMEOUT, async () => {
  renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

  expect(await screen.findByText("No messages recorded for this session")).toBeDefined();
});

test("a reply links each call whose result it read", RENDER_TIMEOUT, async () => {
  server.use(
    getMessagesMockHandler(
      messagePage([
        toolUse("bash", "Bash"),
        toolResult("bash", "/work/demo"),
        message("r", "assistant", blocks(text("Done")), { turnId: "t1" }),
      ]),
    ),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

  const reply = await screen.findByRole("article", { name: "Response" });
  expect(within(reply).getByText(/^Read the result of/u)).toBeDefined();
  const link = within(reply).getByRole("link", { name: "Bash, 1 line" });
  expect(link.getAttribute("href")).toBe("#call-bash");
  expect(document.getElementById("call-bash")).not.toBeNull();
});

test("the turn rail has a tick for each turn", RENDER_TIMEOUT, async () => {
  server.use(
    getMessagesMockHandler(
      messagePage(
        ["t1", "t2", "t3"].map((turnId) =>
          message(`p-${turnId}`, "user", blocks(text(`Prompt of ${turnId}`)), { turnId }),
        ),
      ),
    ),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

  // Below a 1100px window the rail hides, so the query takes hidden elements too.
  const rail = await screen.findByRole("navigation", { name: "Turns", hidden: true });
  const ticks = within(rail).getAllByRole("button", { hidden: true });
  expect(ticks.map((tick) => tick.getAttribute("aria-label"))).toEqual([
    "Turn 1: Prompt of t1",
    "Turn 2: Prompt of t2",
    "Turn 3: Prompt of t3",
  ]);
});

test("the header read asks for the tree the page shows", RENDER_TIMEOUT, async () => {
  const asked: Array<string | null> = [];
  server.use(
    getGetSessionMockHandler(({ request }) => {
      asked.push(new URL(request.url).searchParams.get("include_tree"));
      return sessionDetail({ id: SESSION_ID });
    }),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  expect(await screen.findByRole("region", { name: "Session" })).toBeDefined();
  expect(asked).toEqual(["true"]);
});

test("a child session's header links its parent", RENDER_TIMEOUT, async () => {
  const tree: SessionTree = {
    root_session_id: PARENT_ID,
    nodes: [
      {
        session: sessionSummary({ id: PARENT_ID, title: "Write the plan" }),
        tree: treeRollup({ child_session_count: 1 }),
        tree_parent_session_id: null,
      },
      {
        session: sessionSummary({
          id: SESSION_ID,
          title: "Search the callers",
          parent_session_id: PARENT_ID,
          root_session_id: PARENT_ID,
          relation: "subagent",
        }),
        tree: treeRollup({}),
        tree_parent_session_id: PARENT_ID,
      },
    ],
  };
  server.use(
    getGetSessionMockHandler({
      ...sessionDetail({
        id: SESSION_ID,
        title: "Search the callers",
        parent_session_id: PARENT_ID,
        root_session_id: PARENT_ID,
        relation: "subagent",
      }),
      root_tree: tree,
    }),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  const header = await screen.findByRole("region", { name: "Session" });
  expect(await within(header).findByText("Subagent of")).toBeDefined();
  const parent = await within(header).findByRole("link", { name: "Write the plan" });
  expect(parent.getAttribute("href")).toBe(`/sessions/${PARENT_ID}`);
});

test("a session that fails to load shows its problem's text", RENDER_TIMEOUT, async () => {
  server.use(
    http.get(`*${getGetSessionUrl(SESSION_ID)}`, () =>
      HttpResponse.json(
        {
          type: "/problems/not-found",
          title: "Not found",
          status: 404,
          detail: "no session with that id",
        },
        { status: 404, headers: { "content-type": "application/problem+json" } },
      ),
    ),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("Not found.");
  // The problem's own text waits in the row's details tip.
  fireEvent.click(within(alert).getByRole("button", { name: "Error details" }));
  expect(await screen.findByText(/no session with that id/u)).toBeDefined();
});

test(
  "a failed refresh keeps the header's and the timeline's last good data under the error",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          title: "Fix the flaky test",
          status: "unknown",
          end: null,
          last_activity_at: new Date(Date.now() - 60_000).toISOString(),
        }),
      ),
    );
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const header = await screen.findByRole("region", { name: "Session" });
    await within(header).findByText("Fix the flaky test");
    await screen.findByRole("treeitem", { name: /Turn 2/u });

    // A 404 isn't retried, so each refresh fails at once.
    const notFound = () =>
      HttpResponse.json(
        { type: "/problems/not-found", title: "Not found", status: 404 },
        { status: 404, headers: { "content-type": "application/problem+json" } },
      );
    // The facts show a settle once, so the timeline reads again and fails; then the facts fail
    // too.
    let factsReads = 0;
    server.use(
      http.get(`*${getGetSessionUrl(SESSION_ID)}`, () => {
        factsReads += 1;
        return factsReads === 1
          ? HttpResponse.json(
              sessionDetail({
                id: SESSION_ID,
                title: "Fix the flaky test",
                status: "unknown",
                end: null,
                last_activity_at: new Date(Date.now() - 60_000).toISOString(),
                settled_at: new Date().toISOString(),
              }),
            )
          : notFound();
      }),
      http.get(`*${getTimelineUrl(SESSION_ID)}`, notFound),
    );
    refocus();
    await waitFor(() => {
      expect(screen.getAllByRole("button", { name: /Showing data from /u })).toHaveLength(1);
    });
    refocus();

    // The facts' failure shows over the header's last good facts, and the timeline keeps its own
    // warning beside it.
    expect((await within(header).findByRole("alert")).textContent).toContain("Showing data from");
    expect(
      screen
        .getAllByRole("button", { name: /Showing data from /u })
        .filter((warning) => !header.contains(warning)),
    ).toHaveLength(1);
    expect(within(header).getByText("Fix the flaky test")).toBeDefined();
    expect(screen.getByRole("treeitem", { name: /Turn 2/u })).toBeDefined();
  },
);

/** The warning by a panel's title when its refresh failed with data still shown. */
const REFRESH_WARNING = /^Couldn't refresh: /u;

const WAIT: StepDetail = {
  kind: "wait",
  wait_kind: "permission",
  permission_decision: "allow",
  decision_source: "user",
};

/** A model message in turn t1 asking for `name`, with call id `id`. */
function toolUse(id: string | null, name: string, input = "{}"): Message {
  return message(
    `use-${String(id)}`,
    "assistant",
    blocks({ type: "tool_use", tool_call_id: id, name, input }),
    { turnId: "t1" },
  );
}

/** The revision of a stored result row in the reveal tests, which is not its message's. */
const RESULT_REVISION = { normalizer_version: 4, content_hash: "9007199254740993" } as const;

/** A line in turn t1 carrying call `id`'s result: `content`, or text the line itself holds. */
function toolResult(
  id: string | null,
  content: ToolResultContent | string,
  isError = false,
): Message {
  return message(
    `result-${String(id)}`,
    "user",
    blocks({
      type: "tool_result",
      tool_call_id: id,
      content: typeof content === "string" ? { kind: "inline", text: content } : content,
      is_error: isError,
    }),
    { turnId: "t1" },
  );
}

/** Opens a folded `<details>` by its summary, as a click does in a browser. */
function openDetails(summary: HTMLElement) {
  const details = summary.closest("details");
  if (details === null) throw new Error("the summary sits in no details");
  act(() => {
    details.open = true;
    details.dispatchEvent(new Event("toggle"));
  });
}

test(
  "a turn's band counts its errors and denials, and its rail tick turns red for the error",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 30 }),
          step("bad", BASH, { turnId: "t1", startSecond: 1, status: "error" }),
          step("no", BASH, { turnId: "t1", startSecond: 2, status: "denied" }),
        ],
        next_page_token: null,
      }),
      getMessagesMockHandler(
        messagePage([message("p", "user", blocks(text("Run the tests")), { turnId: "t1" })]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    const turn = await screen.findByRole("region", { name: "Turn 1" });
    expect(await within(turn).findByText("1 error")).toBeDefined();
    expect(within(turn).getByText("1 denied")).toBeDefined();
    const rail = screen.getByRole("navigation", { name: "Turns", hidden: true });
    const tick = within(rail).getByRole("button", { name: "Turn 1: Run the tests", hidden: true });
    // The tick's card names the error beside the band's own count.
    hover(tick);
    await waitFor(() => {
      expect(screen.getAllByText("1 error")).toHaveLength(2);
    });
  },
);

test(
  "a folded call keeps its arguments and result out of the page until it opens, then joins them",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getTimelineMockHandler({
        items: [step("t1", TURN, { durationSeconds: 30 }), step("bash", BASH, { turnId: "t1" })],
        next_page_token: null,
      }),
      getMessagesMockHandler(
        messagePage([
          toolUse("bash", "Bash", '{"cmd":"pwd","workdir":"/work/demo"}'),
          toolResult("bash", "/work/demo"),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    const summary = await screen.findByText("Bash");
    expect(screen.queryByRole("region", { name: "Code" })).toBeNull();
    openDetails(summary);
    const [input, output] = screen.getAllByRole("region", { name: "Code" });
    expect(input?.textContent).toBe('$ pwd\n\n{\n  "workdir": "/work/demo"\n}');
    expect(output?.textContent).toBe("/work/demo");
  },
);

test(
  "a call whose result isn't stored yet says so, where an empty result counts no lines",
  RENDER_TIMEOUT,
  async () => {
    const ok = { ...BASH, exit_code: null };
    server.use(
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 30 }),
          step("bash", ok, { turnId: "t1" }),
          step("empty", ok, { turnId: "t1" }),
        ],
        next_page_token: null,
      }),
      getMessagesMockHandler(
        messagePage([
          toolUse("bash", "Bash"),
          toolUse("empty", "Bash"),
          toolResult("bash", { kind: "unstored", row_id: "bash" }),
          toolResult("empty", ""),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    await screen.findByText("2 tool calls");
    const unstored = document.getElementById("call-bash");
    const empty = document.getElementById("call-empty");
    if (unstored === null || empty === null) throw new Error("a call has no line");
    expect(within(unstored).getByText("not stored yet")).toBeDefined();
    expect(within(unstored).queryByText("0 lines")).toBeNull();
    expect(within(empty).getByText("0 lines")).toBeDefined();
    openDetails(within(unstored).getByText("Bash"));
    expect(screen.getByText("Result not stored yet")).toBeDefined();
    expect(screen.getAllByRole("region", { name: "Code" })).toHaveLength(1);
  },
);

test(
  "Conversation expands and collapses every call, then opens the exact call in Timeline",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 30 }),
          step("first", BASH, { turnId: "t1", startSecond: 1 }),
          step("second", BASH, { turnId: "t1", startSecond: 2 }),
        ],
        next_page_token: null,
      }),
      getMessagesMockHandler(
        messagePage([
          toolUse("first", "Bash", '{"command":"pwd"}'),
          toolUse("second", "Bash", '{"command":"git status"}'),
          toolResult("first", "first exact output"),
          toolResult("second", "second exact output"),
        ]),
      ),
    );
    const router = renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    await screen.findByText("2 tool calls");

    fireEvent.click(screen.getByRole("button", { name: "Expand all" }));
    expect(await screen.findByText("first exact output")).toBeDefined();
    expect(await screen.findByText("second exact output")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Collapse all" }));
    await waitFor(() => {
      expect(screen.queryByText("first exact output")).toBeNull();
      expect(screen.queryByText("second exact output")).toBeNull();
    });
    fireEvent.click(screen.getByRole("button", { name: "Expand all" }));
    await screen.findByText("second exact output");
    const call = document.getElementById("call-second");
    if (call === null) throw new Error("the second call has no line");
    fireEvent.click(within(call).getByRole("button", { name: "Timeline" }));
    await waitFor(() => expect(router.state.location.search).toEqual({ tab: "timeline" }));
    const selected = await screen.findByRole("region", { name: "Selected step" });
    expect(within(selected).getByText("second")).toBeDefined();
    expect(within(selected).getByText("second exact output")).toBeDefined();
    expect(within(selected).queryByText("first exact output")).toBeNull();
  },
);

test(
  "a run of calls counts a call failed by its result, even where its step says ok",
  RENDER_TIMEOUT,
  async () => {
    const ids = ["a", "b", "c", "d"];
    server.use(
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 30 }),
          ...ids.map((id) => step(id, BASH, { turnId: "t1" })),
        ],
        next_page_token: null,
      }),
      getMessagesMockHandler(
        messagePage([
          ...ids.map((id) => toolUse(id, "Bash")),
          ...ids.map((id) => toolResult(id, "out", id === "c")),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    const run = await screen.findByText("4 tool calls");
    const summary = run.closest("summary");
    if (summary === null) throw new Error("the run has no summary");
    expect(within(summary).getByText("1 failed")).toBeDefined();
    expect(run.closest("details")?.open).toBe(true);
    // Only the failed call wears the failure's mark in its row.
    expect(document.getElementById("call-c")?.querySelector("svg.lucide-circle-x")).not.toBeNull();
    expect(document.getElementById("call-b")?.querySelector("svg.lucide-circle-x")).toBeNull();
  },
);

test(
  "a run counts a refused call denied and an interrupted one cancelled, not failed, though their results are errors",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 30 }),
          step("a", BASH, { turnId: "t1" }),
          step("b", BASH, { turnId: "t1", status: "denied" }),
          step("c", BASH, { turnId: "t1", status: "cancelled" }),
        ],
        next_page_token: null,
      }),
      getMessagesMockHandler(
        messagePage([
          ...["a", "b", "c"].map((id) => toolUse(id, "Bash")),
          toolResult("a", "out"),
          toolResult("b", "The user doesn't want to proceed", true),
          toolResult("c", "Interrupted by the user", true),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    const run = await screen.findByText("3 tool calls");
    const summary = run.closest("summary");
    if (summary === null) throw new Error("the run has no summary");
    expect(within(summary).getByText("1 denied")).toBeDefined();
    expect(within(summary).queryByText(/failed/u)).toBeNull();
    const lineB = document.getElementById("call-b");
    const lineC = document.getElementById("call-c");
    if (lineB === null || lineC === null) throw new Error("a call has no line");
    expect(within(lineB).getByText("denied")).toBeDefined();
    expect(within(lineC).getByText("cancelled")).toBeDefined();
  },
);

test(
  "a call and a result the API matched to no stored tool call say so, not that one is missing",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getMessagesMockHandler(messagePage([toolUse(null, "Bash"), toolResult(null, "done")])),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    expect(await screen.findByText("A result not matched to a stored tool call")).toBeDefined();
    openDetails(screen.getByText("Bash"));
    expect(screen.getByText("No result matched to this call")).toBeDefined();
  },
);

test(
  "a subagent's own session, every line on its side chain, shows its conversation",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getMessagesMockHandler(
        messagePage([
          message("s1", "user", blocks(text("Find the callers")), {
            turnId: "t1",
            isSidechain: true,
          }),
          message("s2", "assistant", blocks(text("Three callers")), {
            turnId: "t1",
            isSidechain: true,
          }),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    expect(await screen.findByText("Three callers")).toBeDefined();
    expect(screen.getByText("Find the callers")).toBeDefined();
    expect(screen.queryByText(/side-chain/u)).toBeNull();
  },
);

test("the header names a count of one in the singular", RENDER_TIMEOUT, async () => {
  server.use(
    getTimelineMockHandler({
      items: [step("t1", TURN)],
      next_page_token: null,
    }),
    getGetSessionMockHandler({
      ...sessionDetail({
        id: SESSION_ID,
        turn_count: 1,
        tool_call_count: 1,
        failed_tool_call_count: 1,
      }),
      tree: treeRollup({
        child_session_count: 1,
        cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 1e9, unknown: 0 },
        unpriced_line_count: 1,
      }),
    }),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  const header = await screen.findByRole("region", { name: "Session" });
  await within(header).findByText("Turns");
  fireEvent.click(within(header).getByRole("button", { name: "About turns" }));
  expect(screen.getByText(/^1 prompt from you;/u)).toBeDefined();
  fireEvent.click(within(header).getByRole("button", { name: "About model calls" }));
  expect(screen.getByText("1 tool call.")).toBeDefined();
  expect(screen.getByText(/its 1 child session count/u)).toBeDefined();
  fireEvent.click(within(header).getByRole("button", { name: "About request errors" }));
  expect(screen.getByText("1 failed tool call.")).toBeDefined();
  fireEvent.click(within(header).getByRole("button", { name: "Leaves out 1 unpriced call line" }));
  expect(screen.getByText("Leaves out 1 unpriced call line")).toBeDefined();
});

// A figure is one short value, so the counts behind it sit in its info button.
test.each([
  {
    label: "Turns",
    tip: "40 prompts from you; 0 turns with no starter recorded. 60 turns the harness started.",
  },
  {
    label: "Model calls",
    tip: "1,200 tool calls.The session's own model and tool calls; its 12 child sessions count their own.",
  },
  {
    label: "Request errors",
    tip: "Model requests that failed, with their failed attempts.8 failed tool calls.3 of them retryable.2 tool calls denied.The timeline's Failed filter counts every step that ended in an error: tool calls, model calls and turns.",
  },
])(
  "the $label figure's info button holds the counts behind it",
  RENDER_TIMEOUT,
  async ({ label, tip }) => {
    server.use(
      getTimelineMockHandler({
        items: Array.from({ length: 100 }, (_, index) =>
          step(`turn-${index}`, {
            ...TURN,
            started_by: index < 40 ? "person" : "harness",
          }),
        ),
        next_page_token: null,
      }),
      getGetSessionMockHandler({
        ...sessionDetail({
          id: SESSION_ID,
          turn_count: 100,
          harness_turn_count: 60,
          tool_call_count: 1200,
          error_count: 5,
          retryable_error_count: 3,
          denied_tool_call_count: 2,
          failed_tool_call_count: 8,
        }),
        tree: treeRollup({ child_session_count: 12 }),
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    await within(header).findByText(label);
    fireEvent.click(within(header).getByRole("button", { name: `About ${label.toLowerCase()}` }));
    // The Turns tip reads the starters of every loaded turn, which arrive after the header.
    await waitFor(() => expect(screen.getByRole("dialog").textContent).toBe(tip));
  },
);

test(
  "the Model calls tip names no child sessions for a session with none",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler({
        ...sessionDetail({ id: SESSION_ID }),
        tree: treeRollup({ child_session_count: 0 }),
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    fireEvent.click(await within(header).findByRole("button", { name: "About model calls" }));
    expect(screen.getByRole("dialog").textContent).toBe(
      "20 tool calls.The session's own model and tool calls.",
    );
  },
);

/**
 * Matches the timeline overview's "N spans over …" line by its whole text, which its bold count
 * and duration split across elements.
 */
function overviewLine(pattern: RegExp) {
  return (_: string, element: Element | null) =>
    element?.querySelector(":scope > b") != null && pattern.test(element.textContent);
}

/** The figure tile `label` heads in the header: its value, and the warning line under it if any. */
function figureTile(header: HTMLElement, label: string) {
  const tile = within(header).getByText(label).parentElement;
  const [, value, note] = tile?.children ?? [];
  if (value === undefined) throw new Error(`no ${label} tile`);
  return { value: value.textContent, note: note?.textContent ?? null };
}

test(
  "a turn and a call at one timestamp without ends show no measured session duration",
  RENDER_TIMEOUT,
  async () => {
    const turn = step("turn", TURN, { durationSeconds: null, status: "unknown" });
    const call = step(
      "call",
      { ...LLM_CALL, duration_ms: null, ttft_ms: null },
      {
        durationSeconds: null,
        turnId: turn.id,
      },
    );
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          harness: "antigravity",
          title: "One timestamp",
          start: turn.start,
          last_activity_at: turn.start,
          end: null,
          status: "unknown",
        }),
      ),
      getTimelineMockHandler({ items: [turn, call], next_page_token: null }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const header = await screen.findByRole("region", { name: "Session" });
    await within(header).findByText("Duration");
    expect(figureTile(header, "Duration").value).toBe(NO_VALUE);
    expect(within(header).getByText("Unknown")).toBeDefined();
    expect(await screen.findByText(overviewLine(/^2 spans at one timestamp$/u))).toBeDefined();
    fireEvent.keyDown(screen.getByRole("tree", { name: "Steps" }), { key: "Home" });
    const inspector = within(await screen.findByRole("region", { name: "Selected step" }));
    expect(inspector.getByText("Status").nextElementSibling?.textContent).toBe("Unknown");
    expect(inspector.getByText("Duration").nextElementSibling?.textContent).toBe(NO_VALUE);

    fireEvent.click(screen.getByRole("tab", { name: /^Tree/u }));
    const row = (await screen.findByRole("link", { name: "One timestamp" })).closest("tr");
    const duration = screen.getByRole("columnheader", { name: "Duration" }).closest("th");
    if (!duration) throw new Error("missing duration header");
    expect(row?.cells[duration.cellIndex]?.textContent).toBe(NO_VALUE);
  },
);

test(
  "a stopped session with a stale running flag has no measured tree duration at one timestamp",
  RENDER_TIMEOUT,
  async () => {
    const start = new Date(Date.now() - 3_600_000).toISOString();
    server.use(
      getGetSessionMockHandler({
        ...sessionDetail({
          id: SESSION_ID,
          title: "Idle session",
          start,
          last_activity_at: start,
          end: null,
          status: "unknown",
          is_running: true,
        }),
        tree: treeRollup({ child_session_count: 1, duration_ms: 0 }),
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=tree`);
    const row = (await screen.findByRole("link", { name: "Idle session" })).closest("tr");
    if (!row) throw new Error("missing session tree row");
    expect(within(row).getByText("Unknown")).toBeDefined();
    const duration = screen.getByRole("columnheader", { name: "Duration" }).closest("th");
    if (!duration) throw new Error("missing duration header");
    expect(row.cells[duration.cellIndex]?.textContent).toBe(NO_VALUE);

    const header = await screen.findByRole("region", { name: "Session" });
    fireEvent.click(within(header).getByRole("button", { name: "About duration" }));
    expect(screen.getByText(/^With its 1 child session:/u).textContent).toBe(
      `With its 1 child session: ${NO_VALUE}`,
    );
  },
);

test(
  "the duration tile spans the start to the end, and counts activity after the end",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler({
        ...sessionDetail({
          id: SESSION_ID,
          start: "2026-11-01T01:00:00Z",
          end: "2026-11-01T02:00:00Z",
          end_reason: "other",
          last_activity_at: "2026-11-01T03:00:00Z",
          wait_ms: 90_000,
        }),
        tree: treeRollup({ child_session_count: 2, duration_ms: 4 * 3_600_000 }),
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    await within(header).findByText("Duration");
    expect(figureTile(header, "Duration").value).toBe("2 h 00 m");
    fireEvent.click(within(header).getByRole("button", { name: "About duration" }));
    const durationInfo = screen.getByRole("dialog");
    const [start, end] = within(durationInfo).getAllByRole("time");
    expect(start?.getAttribute("dateTime")).toBe("2026-11-01T01:00:00Z");
    expect(end?.getAttribute("dateTime")).toBe("2026-11-01T02:00:00Z");
    if (end === undefined) throw new Error("the duration tip has no end time");
    hover(end);
    expect(await screen.findByText("2026-11-01T02:00:00Z")).toBeDefined();
    expect(screen.getByText("1 m 30 s").parentElement?.textContent).toBe("1 m 30 s waiting on you");
    expect(screen.getByText(/^With its 2 child sessions:/u).textContent).toBe(
      "With its 2 child sessions: 4 h 00 m",
    );
    const lastActivity = screen.getByText(/^Last activity:/u).querySelector("time");
    expect(lastActivity?.getAttribute("dateTime")).toBe("2026-11-01T03:00:00Z");
    expect(screen.getByText("End reason: other")).toBeDefined();
  },
);

test.each([
  { name: "running", lastActivityAgoMs: 60_000, duration: /so far$/u, end: /Ended: now/u },
  // Without an end the duration tip names the last activity.
  {
    name: "stopped",
    lastActivityAgoMs: 3_600_000,
    duration: /m$/u,
    end: /Ended: last active \S/u,
  },
])(
  "a $name session with no end reads its duration and its end as such",
  RENDER_TIMEOUT,
  async ({ lastActivityAgoMs, duration, end }) => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          status: "unknown",
          start: new Date(Date.now() - 2 * 3_600_000).toISOString(),
          end: null,
          last_activity_at: new Date(Date.now() - lastActivityAgoMs).toISOString(),
        }),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    await within(header).findByText("Duration");
    const tile = figureTile(header, "Duration");
    expect(tile.value).toMatch(duration);
    fireEvent.click(within(header).getByRole("button", { name: "About duration" }));
    expect(screen.getByRole("dialog").textContent).toMatch(end);
  },
);

test(
  "a stopped session with no end names its last activity over its tail",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          status: "unknown",
          end: null,
          last_activity_at: new Date(Date.now() - 3_600_000).toISOString(),
        }),
      ),
      getTimelineMockHandler({ items: TAIL_STEPS, next_page_token: null }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=tail`);

    expect(await screen.findByText(/^last active /u)).toBeDefined();
    expect(screen.queryByText(/no end recorded/u)).toBeNull();
  },
);

/**
 * `count` pull requests numbered from 100 in `repository`, highest first, in the order the API
 * sends them.
 */
function pullRequests(count: number, repository = "acme/notes") {
  return Array.from({ length: count }, (_, index) => {
    const number = 100 + count - 1 - index;
    return {
      kind: "pull_request" as const,
      role: "opened" as const,
      number,
      repository,
      title: null,
      url: `https://example.com/${repository}/pull/${String(number)}`,
      first_seen_at: "2026-11-01T01:00:00Z",
      last_seen_at: "2026-11-01T01:00:00Z",
    };
  });
}

test("an untitled session's page is headed by its first prompt", RENDER_TIMEOUT, async () => {
  const prompt = "Why does the import stall?";
  server.use(
    getGetSessionMockHandler(sessionDetail({ id: SESSION_ID, title: null, first_prompt: prompt })),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  expect(await screen.findByRole("heading", { level: 1, name: prompt })).toBeDefined();
  const header = screen.getByRole("region", { name: "Session" });
  expect(within(header).getByText(prompt).className).toContain("muted-to-ellipsis");
});

test(
  "the header caps its facts: the highest-numbered three of twelve pull requests and +9, the most-used model and +1, a long branch cut in its middle",
  RENDER_TIMEOUT,
  async () => {
    const branch = "feature/a-branch-name-longer-than-a-phone-is-wide";
    const title = "Fix the flaky importer test and rebuild the nightly report page (fix/importer)";
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          title,
          git_branch: branch,
          models: ["claude-opus-4", "claude-haiku-4"],
          artifacts: pullRequests(12),
        }),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    // The header keeps one title line; its full text remains available on hover.
    const heading = await within(header).findByText(title);
    // happy-dom lays nothing out, so the title is made to overflow for its tooltip to open.
    vi.spyOn(HTMLElement.prototype, "scrollWidth", "get").mockReturnValue(1000);
    hover(heading);
    await waitFor(() => expect(screen.getAllByText(title)).toHaveLength(2));

    expect(
      within(header)
        .getAllByRole("link", { name: /^#1\d\d$/u })
        .map((link) => link.textContent),
    ).toEqual(["#111", "#110", "#109"]);
    const more = within(header).getByRole("button", { name: "Show all 12 pull requests" });
    expect(more.textContent).toBe("+9");
    fireEvent.click(more);
    const popover = screen.getByRole("dialog");
    expect(within(popover).getAllByRole("link")).toHaveLength(12);
    expect(within(popover).getAllByRole("link").at(-1)?.getAttribute("href")).toBe(
      "https://example.com/acme/notes/pull/100",
    );

    expect(within(header).getByText("Opus 4")).toBeDefined();
    expect(within(header).queryByText("Haiku 4")).toBeNull();
    expect(within(header).getByRole("button", { name: "Show all 2 models" }).textContent).toBe(
      "+1",
    );

    // The branch keeps its last segment whole and cuts its head.
    const branchValue = within(header).getByText("Branch").nextElementSibling;
    if (!(branchValue instanceof HTMLElement)) throw new Error("the branch has no value");
    expect(branchValue.textContent).toBe(branch);
    expect(
      within(branchValue).getByText("/a-branch-name-longer-than-a-phone-is-wide"),
    ).toBeDefined();
  },
);

test(
  "a session's pull requests across repositories name their repository",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          artifacts: [...pullRequests(1, "acme/notes"), ...pullRequests(1, "acme/scry")],
        }),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    const links = await within(header).findAllByRole("link", { name: /#100$/u });
    expect(links.map((link) => link.textContent)).toEqual(["notes#100", "scry#100"]);
    // The tooltip names the whole repository.
    const [notes, scry] = links;
    if (notes === undefined || scry === undefined) throw new Error("a pull request has no link");
    hover(notes);
    expect(await screen.findByText("acme/notes#100")).toBeDefined();
    hover(scry);
    expect(await screen.findByText("acme/scry#100")).toBeDefined();
  },
);

test.each(["claude-code", "codex"])(
  "the %s header names its canonical repository instead of its worktree",
  RENDER_TIMEOUT,
  async (harness) => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          harness,
          project: "example.com/team/scry",
          cwd: "/work/.worktrees/topic-branch",
          git_branch: "topic-branch",
        }),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const header = await screen.findByRole("region", { name: "Session" });
    const label = await within(header).findByText("Repository");
    const value = label.nextElementSibling;
    if (!(value instanceof HTMLElement)) throw new Error("the repository has no value");
    expect(value.textContent).toBe("team/scry");
    hover(value);
    expect(await screen.findByText(/^example\.com\/team\/scry/u)).toBeDefined();
    expect(within(header).queryByText("Working folder")).toBeNull();
  },
);

test(
  "a remote the server gives no Project reads as the working folder, the remote in its tooltip",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          cwd: "/work/notes",
          project: null,
          git_repository_url: "ssh://example.com:2222/acme/notes",
        }),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const header = await screen.findByRole("region", { name: "Session" });
    await within(header).findByText("Harness");
    expect(within(header).queryByText("Repository")).toBeNull();
    const value = within(header).getByText("Working folder").nextElementSibling;
    if (!(value instanceof HTMLElement)) throw new Error("the working folder has no value");
    expect(value.textContent).toBe("notes");
    hover(value);
    expect(await screen.findByText("ssh://example.com:2222/acme/notes /work/notes")).toBeDefined();
  },
);

test(
  "the header's facts hold their whole text on hover, and a Codex commit stands in for a branch",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          account_emails: ["alexandra.konstantinopoulou@example.com"],
          cwd: "/work/notes",
          // The server's canonical Project for the remote, which the header reads as it is.
          project: "example.com/acme/notes",
          git_repository_url: "https://example.com/acme/notes/",
          codex_git_commit: "1a2b3c4d5e6f7a8b9c0d",
          git_branch: null,
        }),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    await within(header).findByText("Harness");
    // Each fact's value, and its whole text in the tooltip a hover opens (`\n` reads as a space).
    const fact = async (label: string) => {
      const value = within(header).getByText(label).nextElementSibling;
      if (!(value instanceof HTMLElement)) throw new Error(`${label} has no value`);
      hover(value);
      return value;
    };
    expect((await fact("Account")).textContent).toBe("alexandra.konstantinopoulou@example.com");
    await waitFor(() =>
      expect(screen.getAllByText("alexandra.konstantinopoulou@example.com")).toHaveLength(2),
    );
    expect((await fact("Repository")).textContent).toBe("acme/notes");
    expect(
      await screen.findByText("example.com/acme/notes https://example.com/acme/notes/ /work/notes"),
    ).toBeDefined();
    expect((await fact("Branch")).textContent).toBe("1a2b3c4d5e");
  },
);

test(
  "the header names an install's calls by their API key, never by the install's id",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(sessionDetail({ id: SESSION_ID, installs: ["install-1"] })),
    );
    renderPage(`/sessions/${SESSION_ID}`);

    const header = await screen.findByRole("region", { name: "Session" });
    const account = (await within(header).findByText("Account")).nextElementSibling;
    expect(account?.textContent).toBe("API key");
    expect(header.textContent).not.toContain("install-1");
  },
);

test(
  "the header names the host an install's calls ran on once its agent reports a name",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({ id: SESSION_ID, installs: ["install-1"], install_host_names: ["host-a"] }),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}`);

    const header = await screen.findByRole("region", { name: "Session" });
    const account = (await within(header).findByText("Account")).nextElementSibling;
    expect(account?.textContent).toBe("API key on host-a");
  },
);

test(
  "a session's pull requests keep the API's order: the repository named last first, highest number first",
  RENDER_TIMEOUT,
  async () => {
    const pullRequest = (repository: string, number: number, lastSeenAt: string) => ({
      kind: "pull_request" as const,
      role: "opened" as const,
      number,
      repository,
      title: null,
      url: `https://example.com/${repository}/pull/${String(number)}`,
      first_seen_at: "2026-11-01T01:00:00Z",
      last_seen_at: lastSeenAt,
    });
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          artifacts: [
            pullRequest("acme/scry", 158, "2026-11-01T03:00:00Z"),
            pullRequest("acme/scry", 155, "2026-11-01T02:00:00Z"),
            pullRequest("acme/scry", 152, "2026-11-01T02:00:00Z"),
            pullRequest("acme/scry", 148, "2026-11-01T05:00:00Z"),
            pullRequest("acme/notes", 7, "2026-11-01T04:00:00Z"),
          ],
        }),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    const chips = await within(header).findAllByRole("link", { name: /#\d+$/u });
    expect(chips.map((chip) => chip.textContent)).toEqual(["scry#158", "scry#155", "scry#152"]);
    fireEvent.click(within(header).getByRole("button", { name: "Show all 5 pull requests" }));
    expect(
      within(screen.getByRole("dialog"))
        .getAllByRole("link")
        .map((link) => link.textContent),
    ).toEqual(["scry#158", "scry#155", "scry#152", "scry#148", "notes#7"]);
  },
);

test(
  "the header shows no normalizers and leaves out a fact with no value",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler({
        ...sessionDetail({
          id: SESSION_ID,
          models: [],
          account_emails: [],
          git_branch: null,
          cwd: null,
        }),
        normalizer_versions: [{ stream: "claude-code.transcript", version: 3 }],
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    await within(header).findByText("Harness");
    expect(within(header).queryByText(/normalizer|claude-code\.transcript/iu)).toBeNull();
    for (const label of ["Model", "Account", "Repository", "Branch"]) {
      expect(within(header).queryByText(label)).toBeNull();
    }
    // The three facts a session with those fields left out has, then its seven figures, its money
    // named for the top bar's basis.
    expect(
      within(header)
        .getAllByRole("term")
        .map((term) => term.textContent),
    ).toEqual([
      "Harness",
      "Commits",
      "Started",
      "Duration",
      "Turns",
      "Model calls",
      "Tokens",
      "Context peak",
      "Total",
      "Request errors",
    ]);
    const facts = within(header).getAllByRole("definition");
    expect(facts[0]?.textContent).toBe("Claude Code2.1.318");
    // A session whose steps made no commit says so.
    expect(facts[1]?.previousElementSibling?.textContent).toBe("Commits");
    expect(facts[1]?.textContent).toBe("none");
    expect(facts[2]?.previousElementSibling?.textContent).toBe("Started");
    expect(facts[2]?.querySelector("time")?.getAttribute("datetime")).toBe("2026-11-01T01:00:00Z");
    // The recorded version is visible; the entrypoint remains on hover.
    const harness = facts[0];
    if (harness === undefined) throw new Error("the header has no harness fact");
    hover(harness);
    expect(await screen.findByText("Claude Code 2.1.318, from CLI")).toBeDefined();
  },
);

test(
  "a replay of one step, a timeline of one step and a one-byte result read in the singular",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          replay: {
            state: "replaying",
            run: {
              bumps: [],
              ended_at: null,
              owner: null,
              id: "00000000-0000-4000-8000-000000000001",
              session_id: SESSION_ID,
              stall: null,
              started_at: "2026-11-01T01:00:00Z",
              steps_done: 1,
              steps_total: 1,
              trigger: "session",
            },
          },
        }),
      ),
      getTimelineMockHandler({
        items: [step("bash", { ...BASH, result_size_bytes: 1 })],
        next_page_token: null,
      }),
    );
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    expect(await within(header).findByText("Replaying, 1 of 1 step")).toBeDefined();
    expect(await screen.findByText(overviewLine(/^1 span over/u))).toBeDefined();
    fireEvent.click(await screen.findByRole("treeitem", { name: /Bash/u }));
    const selected = screen.getByRole("region", { name: "Selected step" });
    expect(within(selected).getByText("1 byte")).toBeDefined();
  },
);

test.each([
  {
    kind: "low_disk",
    reason: "ClickHouse has 2048 MiB free past its reserve, under the 4096 MiB a replay keeps free",
    badge: "Replay pending, 3 of 9 steps, paused for disk",
  },
  {
    kind: "waiting",
    reason: "waits for its scan to pass its blocks",
    badge: "Replay pending, 3 of 9 steps, stalled",
  },
] as const)(
  "says what holds a session's replay when its run's stall is $kind",
  RENDER_TIMEOUT,
  async ({ kind, reason, badge }) => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          replay: {
            state: "pending",
            run: {
              bumps: [],
              ended_at: null,
              owner: null,
              id: "00000000-0000-4000-8000-000000000001",
              session_id: null,
              stall: { kind, reason, since: "2026-11-01T01:05:00Z" },
              started_at: "2026-11-01T01:00:00Z",
              steps_done: 3,
              steps_total: 9,
              trigger: "all",
            },
          },
        }),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}`);

    const header = await screen.findByRole("region", { name: "Session" });
    expect(await within(header).findByText(badge)).toBeDefined();
  },
);

test(
  "a tool its harness doesn't declare reads apart from a declared other",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getTimelineMockHandler({
        items: [
          step("odd", { ...BASH, name: "Odd", category: "other", shell_stages: [] }),
          step(
            "mystery",
            { ...BASH, name: "Mystery", category: null, shell_stages: [] },
            {
              startSecond: 1,
            },
          ),
        ],
        next_page_token: null,
      }),
    );
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const odd = await screen.findByRole("treeitem", { name: /Odd/u });
    const mystery = screen.getByRole("treeitem", { name: /Mystery/u });
    expect(odd.querySelector("svg.lucide-wrench")).not.toBeNull();
    expect(mystery.querySelector("svg.lucide-wrench")).toBeNull();
    expect(mystery.querySelector("svg.lucide-circle-dashed")).not.toBeNull();

    fireEvent.click(mystery);
    const selected = screen.getByRole("region", { name: "Selected step" });
    expect(within(selected).getByText("Not declared")).toBeDefined();
    fireEvent.click(odd);
    expect(within(selected).getByText("Other")).toBeDefined();
  },
);

test.each([
  { name: "ended", durationSeconds: 1, hasRun: true, status: "Outcome not recorded", ran: "ran" },
  {
    name: "unended",
    durationSeconds: null,
    hasRun: false,
    status: "No end recorded",
    ran: "didn't run",
  },
  {
    name: "unreported",
    durationSeconds: 1,
    hasRun: null,
    status: "Outcome not recorded",
    ran: NO_VALUE,
  },
] as const)(
  "an $name step with an unknown status reads $status, beside whether Codex says it ran",
  RENDER_TIMEOUT,
  async ({ durationSeconds, hasRun, status, ran }) => {
    server.use(
      getTimelineMockHandler({
        items: [
          step(
            "exec",
            { ...BASH, name: "exec", codex_has_run: hasRun },
            { status: "unknown", durationSeconds },
          ),
        ],
        next_page_token: null,
      }),
    );
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    fireEvent.click(await screen.findByRole("treeitem", { name: /exec/u }));
    const selected = screen.getByRole("region", { name: "Selected step" });
    expect(within(selected).getByText(status)).toBeDefined();
    expect(within(selected).getByText("Ran").nextElementSibling?.textContent).toBe(ran);
  },
);

test("a turn a later prompt cut off reads superseded", RENDER_TIMEOUT, async () => {
  server.use(
    getTimelineMockHandler({
      items: [
        step("t1", TURN, { durationSeconds: 60, status: "superseded" }),
        step("t2", TURN, { startSecond: 60, durationSeconds: 30 }),
      ],
      next_page_token: null,
    }),
  );
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  fireEvent.click(await screen.findByRole("treeitem", { name: /Turn 1/u }));
  const selected = screen.getByRole("region", { name: "Selected step" });
  expect(within(selected).getByText("Superseded")).toBeDefined();
});

/** Each row of `table` as its cells' text. */
function tableRows(table: HTMLElement): Array<Array<string | null>> {
  return within(table)
    .getAllByRole("row")
    .map((row) => [...row.children].map((cell) => cell.textContent));
}

/** The value, and the detail line under it, of the hover card row named `name`. */
function cardRow(card: HTMLElement, name: string) {
  const label = within(card).getByText(name);
  const detail = label.parentElement?.nextElementSibling;
  return {
    value: label.nextElementSibling?.textContent ?? null,
    detail: detail instanceof HTMLParagraphElement ? detail.textContent : null,
  };
}

// The tree reports the sum and count of its sessions' reported costs; the child sessions' part is
// the tree's less the session's own, or a dash when none of them reported.
test.each([
  {
    reports: "the root reports nothing and its child session does",
    own: null,
    treeReported: { nano_usd: 3_510_000_000, session_count: 1 },
    rows: [
      ["This session", "≈$1.00", NO_VALUE],
      ["1 child session", "≈$4.00", "$3.51"],
      ["Whole tree", "≈$5.00", "$3.51"],
    ],
  },
  {
    reports: "the root and its child session report",
    own: 1_000_000_000,
    treeReported: { nano_usd: 3_510_000_000, session_count: 2 },
    rows: [
      ["This session", "≈$1.00", "$1.00"],
      ["1 child session", "≈$4.00", "$2.51"],
      ["Whole tree", "≈$5.00", "$3.51"],
    ],
  },
  {
    reports: "the root reports and its child session doesn't",
    own: 1_000_000_000,
    treeReported: { nano_usd: 1_000_000_000, session_count: 1 },
    rows: [
      ["This session", "≈$1.00", "$1.00"],
      ["1 child session", "≈$4.00", NO_VALUE],
      ["Whole tree", "≈$5.00", "$1.00"],
    ],
  },
])(
  "the cost tip pairs the estimate and the reported cost at each scope when $reports",
  RENDER_TIMEOUT,
  async ({ own, treeReported, rows }) => {
    server.use(
      getGetSessionMockHandler({
        ...sessionDetail({
          id: SESSION_ID,
          cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 1e9, unknown: 0 },
          cost_reported_nano_usd: own,
        }),
        tree: treeRollup({
          child_session_count: 1,
          cost_estimated_nano_usd: { included: 3e9, overflow: 0, metered: 2e9, unknown: 0 },
          cost_reported: treeReported,
        }),
        billing: {
          auth_mode: "Chatgpt",
          provider: "OpenAI",
          claude_code_fast_mode_state: null,
          claude_code_fast_mode_disabled_reason: null,
        },
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    // The header's money is the top bar's basis, the total at API prices by default.
    const header = await screen.findByRole("region", { name: "Session" });
    await within(header).findByText("Total");
    expect(figureTile(header, "Total").value).toBe("≈$5.00");

    fireEvent.click(within(header).getByRole("button", { name: "About cost" }));
    const tip = screen.getByRole("dialog");
    for (const [scope, value, reported] of rows) {
      expect(cardRow(tip, scope ?? "")).toEqual({ value, detail: `Reported ${reported}` });
    }
    // Spent repeats only where two billing kinds were spent, so one kind's row is its total. A
    // plan value's row names its meaning for a screen reader.
    expect(["API", "Plan value"].map((kind) => cardRow(tip, kind).value)).toEqual([
      "$2.00",
      "≈Plan value, $3.00",
    ]);
    expect(screen.getByText("Signed in with Chatgpt (OpenAI)")).toBeDefined();
    expect(screen.getByText(/^Estimate is scry's price/u)).toBeDefined();
  },
);

// A scope whose every call is unpriced reads a dash for its estimate, at each of the three scopes.
test.each([
  {
    unpriced: "only the child sessions' calls are",
    own: { metered: 1e9, lines: 0 },
    tree: { metered: 1e9, lines: 3 },
    estimates: ["≈$1.00", NO_VALUE, "≈$1.00"],
  },
  {
    unpriced: "every call is",
    own: { metered: 0, lines: 2 },
    tree: { metered: 0, lines: 5 },
    estimates: [NO_VALUE, NO_VALUE, NO_VALUE],
  },
])(
  "the cost tip's estimate reads a dash where $unpriced unpriced",
  RENDER_TIMEOUT,
  async ({ own, tree, estimates }) => {
    server.use(
      getGetSessionMockHandler({
        ...sessionDetail({
          id: SESSION_ID,
          cost_estimated_nano_usd: { included: 0, overflow: 0, metered: own.metered, unknown: 0 },
          unpriced_line_count: own.lines,
        }),
        tree: treeRollup({
          child_session_count: 1,
          cost_estimated_nano_usd: { included: 0, overflow: 0, metered: tree.metered, unknown: 0 },
          unpriced_line_count: tree.lines,
        }),
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const header = await screen.findByRole("region", { name: "Session" });
    fireEvent.click(await within(header).findByRole("button", { name: "About cost" }));
    const tip = screen.getByRole("dialog");
    expect(
      ["This session", "1 child session", "Whole tree"].map((scope) => cardRow(tip, scope)),
    ).toEqual(estimates.map((value) => ({ value, detail: `Reported ${NO_VALUE}` })));
  },
);

test("a session whose every call is unpriced costs a dash, not $0.00", RENDER_TIMEOUT, async () => {
  server.use(
    getGetSessionMockHandler({
      ...sessionDetail({ id: SESSION_ID, unpriced_line_count: 4 }),
      tree: treeRollup({ unpriced_line_count: 4 }),
    }),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  const header = await screen.findByRole("region", { name: "Session" });
  const cost = (await within(header).findByText("Total")).parentElement;
  expect(cost?.textContent).toBe("Total–");
  expect(
    within(header).getByRole("button", { name: "Leaves out 4 unpriced call lines" }),
  ).toBeDefined();
  fireEvent.click(within(header).getByRole("button", { name: "About cost" }));
  const tip = screen.getByRole("dialog");
  expect(cardRow(tip, "This session")).toEqual({ value: NO_VALUE, detail: `Reported ${NO_VALUE}` });
});

test(
  "a turn's hover card gives its spend the reason billing is unknown and its unpriced lines",
  RENDER_TIMEOUT,
  async () => {
    const unknown: StepDetail = {
      kind: "llm_call",
      duration_ms: null,
      requested_model: "claude-opus-4",
      served_model: "claude-opus-4",
      tokens: {
        input_uncached: 1,
        cache_read: 0,
        cache_write_5m: 0,
        cache_write_1h: 0,
        cache_write_unspecified: 0,
        output: 1,
      },
      cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 0, unknown: 420_000_000 },
      unpriced_line_count: 2,
      cost_reported_nano_usd: null,
      ttft_ms: null,
      stop_reason: null,
      service_tier: null,
      speed: null,
      failed_attempt_count: 0,
    };
    server.use(
      getTimelineMockHandler({
        items: [step("t1", TURN, { durationSeconds: 30 }), step("c", unknown, { turnId: "t1" })],
        next_page_token: null,
      }),
      getMessagesMockHandler(
        messagePage([message("p", "user", blocks(text("Plan it")), { turnId: "t1" })]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    const rail = await screen.findByRole("navigation", { name: "Turns", hidden: true });
    const tick = within(rail).getByRole("button", { name: "Turn 1: Plan it", hidden: true });
    fireEvent.pointerEnter(tick, { pointerType: "mouse" });
    fireEvent.mouseEnter(tick);
    fireEvent.mouseMove(tick);
    await screen.findByText("Cost");
    // The turn costs its total at API prices, which counts billing unknown.
    expect(cardRow(document.body, "Cost").value).toBe("≈$0.42");
    expect(screen.getByText(BILLING_UNKNOWN_REASON)).toBeDefined();
    expect(screen.getByText("Leaves out 2 unpriced call lines")).toBeDefined();
  },
);

test.each([
  {
    name: "finished",
    status: "ok",
    lastActivity: "2026-11-01T01:19:00Z",
    label: "no end recorded",
  },
  { name: "running", status: "unknown", lastActivity: null, label: "running" },
] as const)(
  "a step with no end in a $name session reads $label",
  RENDER_TIMEOUT,
  async ({ status, lastActivity, label }) => {
    // A running session was active within the last six minutes of now.
    const activeAt = lastActivity ?? new Date(Date.now() - 60_000).toISOString();
    server.use(
      getGetSessionMockHandler(
        sessionDetail({ id: SESSION_ID, status, end: null, last_activity_at: activeAt }),
      ),
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 30 }),
          step("w", WAIT, { turnId: "t1", startSecond: 5, durationSeconds: null }),
        ],
        next_page_token: null,
      }),
    );
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const row = await screen.findByRole("treeitem", { name: /Permission wait/u });
    await waitFor(() => {
      expect(row.textContent).toContain(label);
    });
  },
);

test(
  "the Session root wraps turns, folds with arrows and restores its children",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 2_500_000_000, unknown: 0 },
        }),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const tree = await screen.findByRole("tree", { name: "Steps" });
    const root = await within(tree).findByRole("treeitem", { name: /^Session /u });
    expect(root.textContent).toContain("$2.50");
    expect(root.textContent).toContain("20 m 00 s");
    expect(root.getAttribute("aria-level")).toBe("1");
    const second = await within(tree).findByRole("treeitem", { name: /Turn 2/u });
    expect(second.getAttribute("aria-level")).toBe("2");
    fireEvent.click(second);
    fireEvent.keyDown(tree, { key: "ArrowLeft" });
    expect(root.getAttribute("aria-selected")).toBe("true");
    expect(tree.getAttribute("aria-activedescendant")).toBe(root.id);
    const inspector = screen.getByRole("region", { name: "Selected step" });
    expect(within(inspector).getByRole("heading", { name: "Session" })).toBeDefined();
    fireEvent.keyDown(tree, { key: "ArrowLeft" });
    expect(root.getAttribute("aria-expanded")).toBe("false");
    expect(within(tree).getAllByRole("treeitem")).toHaveLength(1);
    fireEvent.keyDown(inspector, { key: "ArrowRight" });
    expect(root.getAttribute("aria-expanded")).toBe("true");
    expect(await within(tree).findByRole("treeitem", { name: /Turn 2/u })).toBeDefined();
    fireEvent.keyDown(inspector, { key: "j" });
    expect(
      (await within(tree).findByRole("treeitem", { name: /Turn 1/u })).getAttribute(
        "aria-selected",
      ),
    ).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Fold every step" }));
    expect(within(tree).getAllByRole("treeitem")).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Unfold every step" }));
    expect(await within(tree).findByRole("treeitem", { name: /Turn 3/u })).toBeDefined();
    fireEvent.change(screen.getByRole("searchbox", { name: "Find a step" }), {
      target: { value: "Turn 2" },
    });
    expect(within(tree).queryByRole("treeitem", { name: /^Session /u })).toBeNull();
    expect(
      within(tree)
        .getByRole("treeitem", { name: /Turn 2/u })
        .getAttribute("aria-level"),
    ).toBe("1");
  },
);

test("the steps point at the selected row only while it is drawn", RENDER_TIMEOUT, async () => {
  const steps = Array.from({ length: 300 }, (_, index) =>
    step(`s${String(index)}`, BASH, { startSecond: index }),
  );
  server.use(getTimelineMockHandler({ items: steps, next_page_token: null }));
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  const tree = await screen.findByRole("tree", { name: "Steps" });
  const [first] = await within(tree).findAllByRole("treeitem");
  if (first === undefined) throw new Error("no row drawn");
  fireEvent.click(first);
  expect(tree.getAttribute("aria-activedescendant")).toBe(first.id);
  act(() => {
    tree.scrollTop = 250 * 32;
    tree.dispatchEvent(new Event("scroll"));
  });
  await waitFor(() => {
    expect(document.getElementById(first.id)).toBeNull();
  });
  const active = tree.getAttribute("aria-activedescendant");
  expect(active === null ? null : document.getElementById(active)).toBeNull();
  expect(active).toBeNull();
});

test(
  "the sticky turn follows virtual scrolling without duplicating its accessible row or ID",
  RENDER_TIMEOUT,
  async () => {
    const steps = [0, 1].flatMap((turn) => {
      const turnId = `t${String(turn + 1)}`;
      return [
        step(turnId, TURN, { startSecond: turn * 60, durationSeconds: 60 }),
        ...Array.from({ length: 45 }, (_, index) =>
          step(`${turnId}-call-${String(index)}`, BASH, {
            turnId,
            startSecond: turn * 60 + index + 1,
          }),
        ),
      ];
    });
    server.use(getTimelineMockHandler({ items: steps, next_page_token: null }));
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const tree = await screen.findByRole("tree", { name: "Steps" });
    await within(tree).findByRole("treeitem", { name: /Turn 1/u });
    async function scrollToTurn(row: number, turnId: string, number: number) {
      act(() => {
        tree.scrollTop = row * 28;
        tree.dispatchEvent(new Event("scroll"));
      });
      await waitFor(() => {
        const pinned = tree.querySelector(`[aria-hidden="true"][data-step-id="${turnId}"]`);
        expect(pinned?.textContent).toContain(`Turn ${String(number)}`);
        expect(
          within(tree).getAllByRole("treeitem", {
            name: new RegExp(`Turn ${String(number)}`, "u"),
          }),
        ).toHaveLength(1);
        const ids = [...tree.querySelectorAll("[id]")].map((element) => element.id);
        expect(new Set(ids).size).toBe(ids.length);
      });
    }
    await scrollToTurn(5, "t1", 1);
    await scrollToTurn(51, "t2", 2);
  },
);

test.each([
  { name: "finished", status: "ok", lastActivity: "2026-11-01T01:19:00Z" },
  { name: "running", status: "unknown", lastActivity: null },
] as const)(
  "a $name session whose facts a focus finds unchanged reads its timeline only once",
  RENDER_TIMEOUT,
  async ({ status, lastActivity }) => {
    const activeAt = lastActivity ?? new Date(Date.now() - 60_000).toISOString();
    let timelineReads = 0;
    server.use(
      getGetSessionMockHandler(
        sessionDetail({ id: SESSION_ID, status, end: null, last_activity_at: activeAt }),
      ),
      getTimelineMockHandler(() => {
        timelineReads += 1;
        return { items: TURNS, next_page_token: null };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const header = await screen.findByRole("region", { name: "Session" });
    await within(header).findByText("Duration");
    await screen.findByRole("tree", { name: "Steps" });

    refocus();
    // A refetch that wasn't due would have arrived by now.
    await waitPastAnyRead();
    expect(timelineReads).toBe(1);
  },
);

/** `detail` with a replay of all its steps under way. */
function replaying(detail: ReturnType<typeof sessionDetail>): ReturnType<typeof sessionDetail> {
  return {
    ...detail,
    session: {
      ...detail.session,
      replay: {
        state: "replaying",
        run: {
          bumps: [],
          ended_at: null,
          owner: null,
          id: "00000000-0000-4000-8000-000000000002",
          session_id: SESSION_ID,
          stall: null,
          started_at: "2026-11-02T01:00:00Z",
          steps_done: 0,
          steps_total: 3,
          trigger: "all",
        },
      },
    },
  };
}

test(
  "a replay's facts change reads the facts with the tree, and the settle after it reads the steps and messages once",
  RENDER_TIMEOUT,
  async () => {
    const finished = sessionDetail({
      id: SESSION_ID,
      status: "ok",
      end: "2026-11-01T01:19:00Z",
      last_activity_at: "2026-11-01T01:19:00Z",
      settled_at: "2026-11-01T01:20:00Z",
    });
    const reads = countReads(finished);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    await waitFor(() => {
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
    });
    const answerFacts = (detail: typeof finished) => {
      server.use(
        getGetSessionMockHandler(() => {
          reads.session += 1;
          return detail;
        }),
      );
    };

    // A replay starts; nothing is stored again yet.
    answerFacts(replaying(finished));
    sendLive(sessionChange({ part: "facts" }), "1");
    await waitFor(() => {
      expect(reads.session).toBe(2);
    });
    expect([reads.timeline, reads.messages]).toEqual([1, 1]);

    // The settle after it stores the replayed rows, which the page reads once.
    answerFacts({
      ...finished,
      session: { ...finished.session, settled_at: "2026-11-01T02:00:00Z" },
    });
    sendLive(sessionChange({ part: "facts" }), "2");
    await waitFor(() => {
      expect([reads.session, reads.timeline, reads.messages]).toEqual([3, 2, 2]);
    });
    // A second read would have arrived by now.
    await waitPastAnyRead();
    expect([reads.session, reads.timeline, reads.messages]).toEqual([3, 2, 2]);
  },
);

test(
  "a running session whose facts answer last reads its steps and messages once per settle",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    const running = (settledAtMs: number) =>
      sessionDetail({
        id: SESSION_ID,
        status: "unknown",
        end: null,
        last_activity_at: new Date(activeAtMs).toISOString(),
        settled_at: new Date(settledAtMs).toISOString(),
      });
    let timelineReads = 0;
    let messagesReads = 0;
    server.use(
      getGetSessionMockHandler(running(activeAtMs)),
      getTimelineMockHandler(() => {
        timelineReads += 1;
        return { items: TURNS, next_page_token: null };
      }),
      getMessagesMockHandler(() => {
        messagesReads += 1;
        return messagePage([]);
      }),
    );
    const router = renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    await waitFor(() => {
      expect([timelineReads, messagesReads]).toEqual([1, 1]);
      expect(router.options.context.queryClient.isFetching()).toBe(0);
    });

    // Focus rereads only the facts. Their new settle triggers both list reads.
    let factsAnswered = false;
    server.use(
      getGetSessionMockHandler(() => {
        factsAnswered = true;
        return running(activeAtMs + 10_000);
      }),
    );
    refocus();
    await waitFor(() => {
      expect(factsAnswered).toBe(true);
      expect([timelineReads, messagesReads]).toEqual([2, 2]);
    });
    // A second read the new facts started would have arrived by now.
    await waitPastAnyRead();
    expect([timelineReads, messagesReads]).toEqual([2, 2]);
  },
);

test(
  "a finished session that settled while its page was away reads its steps and messages once on return",
  RENDER_TIMEOUT,
  async () => {
    const finished = (settledAt: string) =>
      sessionDetail({
        id: SESSION_ID,
        status: "ok",
        end: "2026-11-01T01:19:00Z",
        last_activity_at: "2026-11-01T01:19:00Z",
        settled_at: settledAt,
      });
    let timelineReads = 0;
    let messagesReads = 0;
    server.use(
      getGetSessionMockHandler(finished("2026-11-01T01:20:00Z")),
      getTimelineMockHandler(() => {
        timelineReads += 1;
        return { items: TURNS, next_page_token: null };
      }),
      getMessagesMockHandler(() => {
        messagesReads += 1;
        return messagePage([]);
      }),
    );
    const router = renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    await waitFor(() => {
      expect([timelineReads, messagesReads]).toEqual([1, 1]);
    });
    await act(() =>
      router.navigate({ to: "/sessions/$sessionId", params: { sessionId: PARENT_ID } }),
    );
    await waitFor(() => {
      expect([timelineReads, messagesReads]).toEqual([2, 2]);
    });

    // A settle, in facts that answer after the steps and messages already have.
    let factsAnswered = false;
    server.use(
      getGetSessionMockHandler(async () => {
        await waitFor(() => {
          expect([timelineReads, messagesReads]).toEqual([3, 3]);
        });
        factsAnswered = true;
        return finished("2026-11-01T01:29:00Z");
      }),
    );
    // Away longer than a read stays fresh, so the return reads the facts again.
    vi.useFakeTimers({ toFake: ["Date"] });
    try {
      vi.setSystemTime(Date.now() + 31_000);
      await act(() =>
        router.navigate({ to: "/sessions/$sessionId", params: { sessionId: SESSION_ID } }),
      );
      await waitFor(() => {
        expect(factsAnswered).toBe(true);
      });
      // A second read the new facts started would have arrived by now.
      await waitPastAnyRead();
      expect([timelineReads, messagesReads]).toEqual([3, 3]);
    } finally {
      vi.useRealTimers();
    }
  },
);

test(
  "a running session's open step in a turn that has ended stops at the turn's end in Turn by turn",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          status: "unknown",
          end: null,
          last_activity_at: new Date(Date.now() - 60_000).toISOString(),
        }),
      ),
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 30 }),
          step("w", WAIT, { turnId: "t1", startSecond: 6, durationSeconds: null }),
        ],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=statistics`);

    const row = (await screen.findByText("Turn 1")).closest("tr");
    const marks = [...(row?.querySelectorAll<HTMLElement>("td:nth-child(2) i") ?? [])].map(
      (mark) => [mark.style.getPropertyValue("--start"), mark.style.getPropertyValue("--width")],
    );
    // The turn's track, then the wait from 6 s to the turn's end at 30 s.
    expect(marks).toEqual([
      ["0%", "max(1px, 100%)"],
      ["20%", "max(1px, 80%)"],
    ]);
  },
);

test(
  "a turn whose context shrank draws its last context and the decrease from its starting context",
  RENDER_TIMEOUT,
  async () => {
    const call = (input: number): StepDetail => ({
      kind: "llm_call",
      duration_ms: null,
      requested_model: "claude-opus-4",
      served_model: "claude-opus-4",
      tokens: {
        input_uncached: input,
        cache_read: 0,
        cache_write_5m: 0,
        cache_write_1h: 0,
        cache_write_unspecified: 0,
        output: 1,
      },
      cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 1, unknown: 0 },
      unpriced_line_count: 0,
      cost_reported_nano_usd: null,
      ttft_ms: null,
      stop_reason: null,
      service_tier: null,
      speed: null,
      failed_attempt_count: 0,
    });
    server.use(
      getGetSessionMockHandler(sessionDetail({ id: SESSION_ID, context_window_tokens: 200_000 })),
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 30 }),
          step("first", call(180_000), { turnId: "t1", startSecond: 1 }),
          step("last", call(40_000), { turnId: "t1", startSecond: 10 }),
        ],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=statistics`);

    const label = await screen.findByText(/^40(?:\.0)?K$/u);
    const stretches = [...(label.parentElement?.querySelectorAll("i") ?? [])];
    const marks = stretches.map((mark) => [
      mark.style.getPropertyValue("--start"),
      mark.style.getPropertyValue("--width"),
    ]);
    expect(marks).toEqual([
      ["0%", "max(1px, 20%)"],
      ["20%", "max(1px, 70%)"],
    ]);
    // The filled part ends at 40K; the outlined decrease reaches the starting 180K of 200K.
    expect(stretches[1]?.className).toContain("ring-inset");
  },
);

/** Answers the session page's three reads with `detail`, counting each endpoint's requests. */
function countReads(detail: ReturnType<typeof sessionDetail>) {
  const reads = { session: 0, timeline: 0, messages: 0 };
  server.use(
    getGetSessionMockHandler(() => {
      reads.session += 1;
      return detail;
    }),
    getTimelineMockHandler(() => {
      reads.timeline += 1;
      return { items: TURNS, next_page_token: null };
    }),
    getMessagesMockHandler(() => {
      reads.messages += 1;
      return messagePage([]);
    }),
  );
  return reads;
}

/** Moves the page's intervals, the shell's refresh timer and each query's polling, `ms` on. */
async function advanceIntervals(ms: number) {
  act(() => {
    vi.advanceTimersByTime(ms);
  });
  // A read the intervals started would have arrived by now.
  await waitPastAnyRead();
}

test.each([
  { facts: "stored after its end", end: "2026-11-01T01:19:00Z" },
  // A harness clock ahead of ClickHouse's.
  { facts: "stored before its recorded end", end: "2026-11-01T01:20:05Z" },
])(
  "a finished session whose facts were $facts reads nothing again while its page stays open for two minutes",
  RENDER_TIMEOUT,
  async ({ end }) => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      const reads = countReads(
        sessionDetail({
          id: SESSION_ID,
          status: "ok",
          end,
          last_activity_at: end,
          settled_at: "2026-11-01T01:20:00Z",
        }),
      );
      renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
      await screen.findByRole("tree", { name: "Steps" });
      await waitFor(() => {
        expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
      });

      await advanceIntervals(120_000);
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
    } finally {
      vi.useRealTimers();
    }
  },
);

/**
 * A pass's transcript `from` just before m2: like the server's, it sorts between two messages'
 * positions, which the fixtures set to their ids.
 */
const BEFORE_M2 = "m1~";

/** Another session of the page's tree. */
const CHILD_ID = "d".repeat(32);

/**
 * Answers the transcript's reads with the messages `transcript()` holds after each read's page
 * token, in one page, and returns the page tokens read, in order.
 */
function answerTranscript(transcript: () => Message[]) {
  const pageTokens: Array<string | null> = [];
  server.use(
    getMessagesMockHandler(({ request }) => {
      const pageToken = new URL(request.url).searchParams.get("page_token");
      pageTokens.push(pageToken);
      return messagePage(
        transcript().filter((held) => pageToken === null || held.position > pageToken),
      );
    }),
  );
  return pageTokens;
}

test(
  "a transcript change reads the messages after its place, adding new ones and replacing the held ones it rewrote",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    const reads = countReads(runningDetail(activeAtMs, activeAtMs));
    let transcript = [
      message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
      message("m2", "assistant", blocks(text("Working")), { turnId: "t1" }),
    ];
    const pageTokens = answerTranscript(() => transcript);
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Working")).toBeDefined();

    // A pass rewrites m2, whose content arrived late, and writes m3 after it.
    transcript = [
      message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
      message("m2", "assistant", blocks(text("Worked it out")), { turnId: "t1" }),
      message("m3", "assistant", blocks(text("Done")), { turnId: "t1" }),
    ];
    sendLive(sessionChange({ part: "transcript", from: BEFORE_M2 }), "1");
    expect(await screen.findByText("Done")).toBeDefined();
    expect(screen.getByText("Worked it out")).toBeDefined();
    expect(screen.queryByText("Working")).toBeNull();
    expect(screen.getByText("Run it")).toBeDefined();
    expect(pageTokens).toEqual([null, BEFORE_M2]);
    expect([reads.session, reads.timeline]).toEqual([1, 1]);
  },
);

test(
  "transcript changes during a read merge into one read after it, from the earliest place",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    let transcript = [
      message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
      message("m2", "assistant", blocks(text("Working")), { turnId: "t1" }),
    ];
    const pageTokens: Array<string | null> = [];
    let nextHold: Promise<void> | null = null;
    server.use(
      getMessagesMockHandler(async ({ request }) => {
        const pageToken = new URL(request.url).searchParams.get("page_token");
        pageTokens.push(pageToken);
        // The messages as they stood when the request arrived, however long its answer waits.
        const page = messagePage(
          transcript.filter((held) => pageToken === null || held.position > pageToken),
        );
        const hold = nextHold;
        nextHold = null;
        if (hold !== null) await hold;
        return page;
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Working")).toBeDefined();

    // A pass writes m3, and the read of it waits.
    const firstRead = holdAnswer();
    nextHold = firstRead.held;
    transcript = [
      ...transcript,
      message("m3", "assistant", blocks(text("Step three")), { turnId: "t1" }),
    ];
    sendLive(sessionChange({ part: "transcript", from: "m2" }), "1");
    await waitFor(() => {
      expect(nextHold).toBeNull();
    });

    // Two more passes land meanwhile: one rewrites m2, and one writes m4.
    transcript = [
      message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
      message("m2", "assistant", blocks(text("Worked it out")), { turnId: "t1" }),
      message("m3", "assistant", blocks(text("Step three")), { turnId: "t1" }),
      message("m4", "assistant", blocks(text("Step four")), { turnId: "t1" }),
    ];
    sendLive(sessionChange({ part: "transcript", from: BEFORE_M2 }), "2");
    sendLive(sessionChange({ part: "transcript", from: "m3" }), "3");
    firstRead.release();
    expect(await screen.findByText("Step four")).toBeDefined();
    expect(screen.getByText("Worked it out")).toBeDefined();
    // A further read would have arrived by now.
    await waitPastAnyRead();
    expect(pageTokens).toEqual([null, "m2", BEFORE_M2]);
  },
);

test(
  "a hidden tab closes the live feed and reads nothing, and showing it again resumes after the last event",
  RENDER_TIMEOUT,
  async () => {
    const reads = countReads(sessionDetail({ id: SESSION_ID }));
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    await waitFor(() => {
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
    });
    sendLive(sessionChange({ part: "steps" }), "7");
    await waitFor(() => {
      expect(reads.timeline).toBe(2);
    });

    const shownFeed = liveFeed();
    const feedCount = feeds.length;
    setTabVisibility("hidden");
    expect(shownFeed.isClosed).toBe(true);
    // A read would have arrived by now.
    await waitPastAnyRead();
    expect(reads).toEqual({ session: 1, timeline: 2, messages: 1 });
    expect(feeds).toHaveLength(feedCount);

    setTabVisibility("visible");
    expect(feeds).toHaveLength(feedCount + 1);
    expect(liveFeed().url.searchParams.get("last_event_id")).toBe("7");
    sendLive(sessionChange({ part: "steps" }), "8");
    await waitFor(() => {
      expect(reads.timeline).toBe(3);
    });
  },
);

test(
  "a resync reads the facts with the tree, the timeline and every page of the transcript again",
  RENDER_TIMEOUT,
  async () => {
    const reads = countReads(sessionDetail({ id: SESSION_ID }));
    const pageReads = { first: 0, second: 0 };
    server.use(
      getMessagesMockHandler(({ request }) => {
        if (new URL(request.url).searchParams.get("page_token") === "page-2") {
          pageReads.second += 1;
          return messagePage([
            message("m2", "assistant", blocks(text("Working")), { turnId: "t1" }),
          ]);
        }
        pageReads.first += 1;
        return {
          items: [message("m1", "user", blocks(text("Run it")), { turnId: "t1" })],
          next_page_token: "page-2",
        };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    const readCounts = () => [reads.session, reads.timeline, pageReads.first, pageReads.second];
    await waitFor(() => {
      expect(readCounts()).toEqual([1, 1, 1, 1]);
    });

    // A resync carries the newest event's id, so the next feed resumes after it.
    sendLive({ kind: "resync" }, "9");
    await waitFor(() => {
      expect(readCounts()).toEqual([2, 2, 2, 2]);
    });
    setTabVisibility("hidden");
    setTabVisibility("visible");
    expect(liveFeed().url.searchParams.get("last_event_id")).toBe("9");
  },
);

test(
  "a facts change of another session of the tree reads the facts with the tree, and a steps change of this one only the timeline",
  RENDER_TIMEOUT,
  async () => {
    const reads = countReads(sessionDetail({ id: SESSION_ID }));
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    await waitFor(() => {
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
    });

    sendLive(sessionChange({ part: "facts", sessionId: CHILD_ID }), "1");
    await waitFor(() => {
      expect(reads).toEqual({ session: 2, timeline: 1, messages: 1 });
    });

    // The other session's steps aren't on this page.
    sendLive(sessionChange({ part: "steps", sessionId: CHILD_ID }), "2");
    // A read would have arrived by now.
    await waitPastAnyRead();
    expect(reads).toEqual({ session: 2, timeline: 1, messages: 1 });

    sendLive(sessionChange({ part: "steps" }), "3");
    await waitFor(() => {
      expect(reads.timeline).toBe(2);
    });
    await waitPastAnyRead();
    expect(reads).toEqual({ session: 2, timeline: 2, messages: 1 });
  },
);

test(
  "the live feed names the session, and once its facts load its tree's root, resuming after the last event",
  RENDER_TIMEOUT,
  async () => {
    const facts = holdAnswer();
    server.use(
      getGetSessionMockHandler(async () => {
        await facts.held;
        return sessionDetail({ id: SESSION_ID, root_session_id: PARENT_ID });
      }),
    );
    renderPage(`/sessions/${SESSION_ID}`);
    await waitFor(() => {
      expect(feeds.length).toBeGreaterThan(0);
    });
    const firstFeed = liveFeed();
    expect(firstFeed.url.pathname).toBe("/api/v0/live");
    expect([...firstFeed.url.searchParams]).toEqual([["session", SESSION_ID]]);

    sendLive(sessionChange({ part: "costs" }), "5");
    facts.release();
    await waitFor(() => {
      expect(liveFeed()).not.toBe(firstFeed);
    });
    expect(firstFeed.isClosed).toBe(true);
    expect([...liveFeed().url.searchParams]).toEqual([
      ["session", SESSION_ID],
      ["tree", PARENT_ID],
      ["last_event_id", "5"],
    ]);
  },
);

test(
  "reconnects let both first pages finish and queue one refresh for the latest gap",
  RENDER_TIMEOUT,
  async () => {
    const first = holdAnswer();
    const refresh = holdAnswer();
    let timelines = 0;
    let transcripts = 0;
    server.use(
      getTimelineMockHandler(async () => {
        timelines += 1;
        const items = timelines <= 2 ? TURNS.slice(0, 2) : TURNS;
        await (timelines <= 2 ? first.held : refresh.held);
        return { items, next_page_token: null };
      }),
      getMessagesMockHandler(async () => {
        transcripts += 1;
        const prompt = transcripts <= 2 ? "Before reconnect" : "After reconnect";
        await (transcripts <= 2 ? first.held : refresh.held);
        return messagePage([message("m1", "user", blocks(text(prompt)), { turnId: "t1" })]);
      }),
    );
    renderPage(`/sessions/${SESSION_ID}`);
    await waitFor(() => {
      expect(liveFeed().url.searchParams.get("tree")).toBe(SESSION_ID);
      expect([timelines, transcripts]).toEqual([1, 1]);
    });
    act(() => {
      liveFeed().open();
    });
    await waitFor(() => expect([timelines, transcripts]).toEqual([2, 2]));

    // The replacements answer across two reconnects, before the queued refresh answers.
    act(() => {
      liveFeed().open();
      liveFeed().open();
    });
    first.release();
    expect(await screen.findByText("Before reconnect")).toBeDefined();
    fireEvent.click(screen.getByRole("tab", { name: /^Timeline/u }));
    expect(await screen.findByText(overviewLine(/^2 spans over/u))).toBeDefined();

    refresh.release();
    expect(await screen.findByText(overviewLine(/^3 spans over/u))).toBeDefined();
    fireEvent.click(screen.getByRole("tab", { name: /^Conversation/u }));
    expect(await screen.findByText("After reconnect")).toBeDefined();
    expect([timelines, transcripts]).toEqual([3, 3]);
  },
);

async function rewriteBeyondPreview() {
  const transcript = Array.from({ length: 200 }, (_, index) => {
    const id = `m${String(index + 1).padStart(3, "0")}`;
    return message(id, "user", blocks(text(id)), { turnId: "t1", isSidechain: index !== 149 });
  });
  const tokens = answerTranscript(() => transcript);
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
  await waitFor(() => expect(liveFeed().url.searchParams.get("tree")).toBe(SESSION_ID));
  fireEvent.click(screen.getByRole("tab", { name: /^Conversation/u }));
  expect(await screen.findByText("m150")).toBeDefined();

  transcript[149] = message("m150", "user", blocks(text("Updated middle")), { turnId: "t1" });
  return tokens;
}

test(
  "opening the feed after a large first page lands catches a rewrite beyond the preview",
  RENDER_TIMEOUT,
  async () => {
    const tokens = await rewriteBeyondPreview();
    act(() => {
      liveFeed().open();
    });
    expect(await screen.findByText("Updated middle")).toBeDefined();
    expect(screen.queryByText("m150")).toBeNull();
    expect(tokens).toEqual([null, "m100"]);
  },
);

test.each(["before", "after"])(
  "reopening the feed %s the catch-up fails still reads the rewrite beyond the preview",
  RENDER_TIMEOUT,
  async (opening) => {
    const tokens = await rewriteBeyondPreview();
    const failure = holdAnswer();
    server.use(
      http.get(
        `*${getMessagesUrl(SESSION_ID)}`,
        async ({ request }) => {
          tokens.push(new URL(request.url).searchParams.get("page_token"));
          await failure.held;
          return new HttpResponse("upstream failed", { status: 500 });
        },
        { once: true },
      ),
    );
    act(() => {
      liveFeed().open();
    });
    await waitFor(() => expect(tokens).toEqual([null, "m100"]));
    if (opening === "after") {
      failure.release();
      expect(await screen.findByRole("button", { name: REFRESH_WARNING })).toBeDefined();
    }
    act(() => {
      liveFeed().open();
    });
    if (opening === "before") failure.release();
    expect(await screen.findByText("Updated middle")).toBeDefined();
    expect(screen.queryByText("m150")).toBeNull();
    expect(tokens).toEqual([null, "m100", "m100"]);

    act(() => {
      liveFeed().open();
    });
    await waitFor(() => expect(tokens).toEqual([null, "m100", "m100", "m200"]));
  },
);

interface LargeTranscriptFixture {
  readonly transcript: Message[];
  readonly tokens: ReadonlyArray<string | null>;
}

function answerLargeTranscript(
  count: number,
  waitForRequest: (requestNumber: number) => Promise<void> | undefined,
): LargeTranscriptFixture {
  const transcript = Array.from({ length: count }, (_, index) => {
    const id = `m${String(index + 1).padStart(4, "0")}`;
    return message(id, "user", blocks(text(id)), {
      turnId: "t1",
      isSidechain: index !== 149 && index !== count - 1,
    });
  });
  const tokens: Array<string | null> = [];
  server.use(
    getMessagesMockHandler(async ({ request }) => {
      const token = new URL(request.url).searchParams.get("page_token");
      tokens.push(token);
      const remaining = transcript.filter((held) => token === null || held.position > token);
      const items = remaining.slice(0, 1000);
      await waitForRequest(tokens.length);
      return {
        items,
        next_page_token: remaining.length > items.length ? (items.at(-1)?.position ?? null) : null,
      };
    }),
  );
  return { transcript, tokens };
}

test.each(["disconnect", "hidden tab"])(
  "a %s after the expanded transcript loads catches a rewrite before the first event",
  RENDER_TIMEOUT,
  async (gap) => {
    // Let the first open restart the page so only the later gap needs a suffix read.
    const first = holdAnswer();
    const { transcript, tokens } = answerLargeTranscript(200, (requestNumber) =>
      requestNumber === 1 ? first.held : undefined,
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await waitFor(() => {
      expect(liveFeed().url.searchParams.get("tree")).toBe(SESSION_ID);
      expect(tokens).toEqual([null]);
    });
    act(() => {
      liveFeed().open();
    });
    await waitFor(() => expect(tokens).toEqual([null, null]));
    first.release();
    fireEvent.click(screen.getByRole("tab", { name: /^Conversation/u }));
    expect(await screen.findByText("m0150")).toBeDefined();

    // No read is in flight and the feed has no event id to resume from.
    if (gap === "disconnect") {
      act(() => {
        liveFeed().disconnect();
      });
    } else setTabVisibility("hidden");
    transcript[149] = message("m0150", "user", blocks(text("Updated middle")), { turnId: "t1" });
    if (gap === "hidden tab") setTabVisibility("visible");
    act(() => {
      liveFeed().open();
    });
    expect(await screen.findByText("Updated middle")).toBeDefined();
    expect(screen.queryByText("m0150")).toBeNull();
    expect(screen.getByText("m0200")).toBeDefined();
    expect(tokens).toEqual([null, null, "m0100"]);
  },
);

test.each([
  { count: 200, gap: "reopen" },
  { count: 1500, gap: "reopen" },
  { count: 200, gap: "disconnect" },
  { count: 1500, gap: "hidden tab" },
])(
  "a $gap during a successful refresh catches a later rewrite in a $count-message transcript",
  RENDER_TIMEOUT,
  async ({ count, gap }) => {
    const refresh = holdAnswer();
    const initial = count === 200 ? [null] : [null, "m1000"];
    const catchUp = count === 200 ? ["m0100"] : initial;
    const { transcript, tokens } = answerLargeTranscript(count, (requestNumber) =>
      requestNumber === initial.length + 1 ? refresh.held : undefined,
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await waitFor(() => expect(liveFeed().url.searchParams.get("tree")).toBe(SESSION_ID));
    fireEvent.click(screen.getByRole("tab", { name: /^Conversation/u }));
    const last = count === 200 ? "m0200" : "m1500";
    expect(await screen.findByText(last)).toBeDefined();
    transcript[149] = message("m0150", "user", blocks(text("First snapshot")), { turnId: "t1" });
    act(() => {
      liveFeed().open();
    });
    await waitFor(() => expect(tokens).toEqual([...initial, catchUp[0]]));

    // A request can finish on either side of the reconnect with the same old snapshot.
    if (gap === "disconnect") {
      act(() => {
        liveFeed().disconnect();
      });
    } else if (gap === "hidden tab") setTabVisibility("hidden");
    transcript[149] = message("m0150", "user", blocks(text("Updated middle")), { turnId: "t1" });
    if (gap !== "reopen") {
      refresh.release();
      expect(await screen.findByText("First snapshot")).toBeDefined();
      if (gap === "hidden tab") setTabVisibility("visible");
    }
    act(() => {
      liveFeed().open();
    });
    if (gap === "reopen") refresh.release();
    expect(await screen.findByText("Updated middle")).toBeDefined();
    expect(screen.getByText(last)).toBeDefined();
    act(() => {
      liveFeed().open();
    });
    await waitFor(() => expect(tokens).toEqual([...initial, ...catchUp, ...catchUp, last]));
  },
);

test.each(["during", "after"])(
  "opening the feed %s pagination of a large first page keeps the last message visible and refreshes the list once",
  RENDER_TIMEOUT,
  async (opening) => {
    const reads = countReads(sessionDetail({ id: SESSION_ID }));
    const continuation = holdAnswer();
    const refresh = holdAnswer();
    const { transcript, tokens } = answerLargeTranscript(1500, (requestNumber) => {
      if (requestNumber === 2) return continuation.held;
      return requestNumber === 4 ? refresh.held : undefined;
    });
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await waitFor(() => expect(liveFeed().url.searchParams.get("tree")).toBe(SESSION_ID));
    fireEvent.click(screen.getByRole("tab", { name: /^Conversation/u }));
    expect(await screen.findByText("m0150")).toBeDefined();
    await waitFor(() => expect(tokens).toEqual([null, "m1000"]));
    if (opening === "after") {
      continuation.release();
      expect(await screen.findByText("m1500")).toBeDefined();
    }

    transcript[149] = message("m0150", "user", blocks(text("Updated middle")), { turnId: "t1" });
    act(() => {
      liveFeed().open();
    });
    if (opening === "during") {
      await waitFor(() => expect(reads.timeline).toBe(2));
      act(() => {
        liveFeed().open();
      });
      await waitFor(() => expect(reads.timeline).toBe(3));
      expect(tokens).toEqual([null, "m1000"]);
      continuation.release();
    }

    // The original last page stays visible until the entire refresh arrives.
    await waitFor(() => expect(tokens).toHaveLength(4));
    expect(await screen.findByText("m1500")).toBeDefined();
    refresh.release();
    expect(await screen.findByText("Updated middle")).toBeDefined();
    expect(screen.getByText("m1500")).toBeDefined();

    act(() => {
      liveFeed().open();
    });
    await waitFor(() => expect(tokens).toEqual([null, "m1000", null, "m1000", "m1500"]));
  },
);

test(
  "a feed failure during pagination keeps the pending refresh even without a reconnect",
  RENDER_TIMEOUT,
  async () => {
    // Hold the second page so the first open must queue its refresh behind pagination.
    const continuation = holdAnswer();
    const { transcript, tokens } = answerLargeTranscript(1500, (requestNumber) =>
      requestNumber === 2 ? continuation.held : undefined,
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await waitFor(() => expect(liveFeed().url.searchParams.get("tree")).toBe(SESSION_ID));
    fireEvent.click(screen.getByRole("tab", { name: /^Conversation/u }));
    expect(await screen.findByText("m0150")).toBeDefined();
    await waitFor(() => expect(tokens).toEqual([null, "m1000"]));

    transcript[149] = message("m0150", "user", blocks(text("Before open")), { turnId: "t1" });
    act(() => {
      liveFeed().open();
      liveFeed().disconnect();
    });
    continuation.release();
    expect(await screen.findByText("Before open")).toBeDefined();
    expect(screen.getByText("m1500")).toBeDefined();
    expect(tokens).toEqual([null, "m1000", null, "m1000"]);

    // Finishing the queued refresh must leave a later reconnect free to cover the gap.
    transcript[149] = message("m0150", "user", blocks(text("During gap")), { turnId: "t1" });
    act(() => {
      liveFeed().open();
    });
    expect(await screen.findByText("During gap")).toBeDefined();
    expect(screen.getByText("m1500")).toBeDefined();
    expect(tokens).toEqual([null, "m1000", null, "m1000", null, "m1000"]);
  },
);

test(
  "a reconnect during pagination catches a rewrite after the feed restarted the first page",
  RENDER_TIMEOUT,
  async () => {
    const first = holdAnswer();
    const continuation = holdAnswer();
    const { transcript, tokens } = answerLargeTranscript(1500, (requestNumber) => {
      if (requestNumber === 1) return first.held;
      return requestNumber === 3 ? continuation.held : undefined;
    });
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await waitFor(() => {
      expect(liveFeed().url.searchParams.get("tree")).toBe(SESSION_ID);
      expect(tokens).toEqual([null]);
    });

    act(() => {
      liveFeed().open();
    });
    await waitFor(() => expect(tokens).toEqual([null, null, "m1000"]));
    first.release();

    // The held second page already contains the old last message. Only a refresh can see this edit.
    transcript[1499] = message("m1500", "user", blocks(text("Updated last")), { turnId: "t1" });
    act(() => {
      liveFeed().open();
    });
    continuation.release();
    fireEvent.click(screen.getByRole("tab", { name: /^Conversation/u }));
    expect(await screen.findByText("Updated last")).toBeDefined();
    expect(screen.queryByText("m1500")).toBeNull();
    expect(tokens).toEqual([null, null, "m1000", null, "m1000"]);
  },
);

test(
  "opening the feed during the first transcript read picks up a rewrite before subscription",
  RENDER_TIMEOUT,
  async () => {
    const transcript = Array.from({ length: 200 }, (_, index) => {
      const id = `m${String(index + 1).padStart(3, "0")}`;
      return message(id, "user", blocks(text(id)), { turnId: "t1", isSidechain: index !== 149 });
    });
    const firstPage = holdAnswer();
    const tokens: Array<string | null> = [];
    server.use(
      getMessagesMockHandler(async ({ request }) => {
        const token = new URL(request.url).searchParams.get("page_token");
        tokens.push(token);
        const page = messagePage(
          transcript.filter((held) => token === null || held.position > token),
        );
        if (tokens.length === 1) await firstPage.held;
        return page;
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await waitFor(() => {
      expect(liveFeed().url.searchParams.get("tree")).toBe(SESSION_ID);
      expect(tokens).toEqual([null]);
    });

    transcript[149] = message("m150", "user", blocks(text("Updated middle")), { turnId: "t1" });
    act(() => {
      liveFeed().open();
    });
    firstPage.release();
    fireEvent.click(screen.getByRole("tab", { name: /^Conversation/u }));
    expect(await screen.findByText("Updated middle")).toBeDefined();
    expect(screen.queryByText("m150")).toBeNull();
    expect(tokens).toEqual([null, null]);
  },
);

test(
  "opening the feed during the first timeline read picks up a step added before subscription",
  RENDER_TIMEOUT,
  async () => {
    const steps = Array.from({ length: 150 }, (_, index) =>
      step(`s${String(index)}`, BASH, { startSecond: index }),
    );
    const firstPage = holdAnswer();
    let reads = 0;
    server.use(
      getTimelineMockHandler(async () => {
        const items = steps.slice();
        reads += 1;
        if (reads === 1) await firstPage.held;
        return { items, next_page_token: null };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    await waitFor(() => {
      expect(liveFeed().url.searchParams.get("tree")).toBe(SESSION_ID);
      expect(reads).toBe(1);
    });

    steps.push(step("added", BASH, { startSecond: 150 }));
    act(() => {
      liveFeed().open();
    });
    firstPage.release();
    fireEvent.click(screen.getByRole("tab", { name: /^Timeline/u }));
    expect(await screen.findByText(overviewLine(/^151 spans over/u))).toBeDefined();
    expect(reads).toBe(2);
  },
);

test.each([
  { changes: [], from: "m1500" },
  { changes: ["m1400", "m1300", "m1450"], from: "m1300" },
])(
  "opening the feed during pagination keeps all 1,500 messages and catches up from $from",
  RENDER_TIMEOUT,
  async ({ changes, from }) => {
    // Show a message on each page, keeping the rest off the main thread.
    const transcript = Array.from({ length: 1500 }, (_, index) => {
      const id = `m${String(index + 1).padStart(4, "0")}`;
      return message(id, "user", blocks(text(id)), {
        turnId: "t1",
        isSidechain: index !== 0 && index !== 149 && index !== 1499,
      });
    });
    const pages = new Map<string | null, MessagePage>([
      [null, { items: transcript.slice(0, 100), next_page_token: "m0100" }],
      ["m0100", { items: transcript.slice(100, 1100), next_page_token: "m1100" }],
      ["m1100", messagePage(transcript.slice(1100))],
      ["m1300", messagePage(transcript.slice(1300))],
      ["m1500", messagePage([])],
    ]);
    const secondPage = holdAnswer();
    const pageTokens: Array<string | null> = [];
    server.use(
      getMessagesMockHandler(async ({ request }) => {
        const token = new URL(request.url).searchParams.get("page_token");
        pageTokens.push(token);
        const page = pages.get(token);
        if (page === undefined) throw new Error(`cannot answer page ${String(token)}`);
        if (token === "m0100") await secondPage.held;
        return page;
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("m0001")).toBeDefined();
    await waitFor(() => expect(pageTokens).toEqual([null, "m0100"]));

    // A rewrite after the request but before the feed opens produces no event for this page.
    transcript[149] = message("m0150", "user", blocks(text("Updated middle")), { turnId: "t1" });
    pages.set("m0100", { items: transcript.slice(100, 1100), next_page_token: "m1100" });
    act(() => {
      liveFeed().open();
    });
    for (const position of changes) {
      sendLive(sessionChange({ part: "transcript", from: position }), position);
    }
    secondPage.release();
    expect(await screen.findByText("m1500")).toBeDefined();
    const expected = [null, "m0100", "m0100", "m1100", from];
    await waitFor(() => expect(pageTokens).toEqual(expected));
    await waitPastAnyRead();
    expect(screen.getByText("m0001")).toBeDefined();
    expect(screen.getByText("Updated middle")).toBeDefined();
    expect(screen.queryByText("m0150")).toBeNull();
    expect(screen.getByText("m1500")).toBeDefined();
    expect(pageTokens).toEqual(expected);
  },
);

test(
  "a live feed's first open reads the facts, the timeline and the transcript after the last message held, and a reopen after an event nothing",
  RENDER_TIMEOUT,
  async () => {
    const reads = countReads(sessionDetail({ id: SESSION_ID }));
    let transcript = [
      message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
      message("m2", "assistant", blocks(text("Working")), { turnId: "t1" }),
    ];
    const pageTokens = answerTranscript(() => transcript);
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Working")).toBeDefined();
    await waitFor(() => {
      expect(liveFeed().url.searchParams.get("tree")).toBe(SESSION_ID);
    });
    expect(reads.session).toBe(1);

    // The agent wrote a message between the page's reads and its subscription.
    transcript = [
      ...transcript,
      message("m3", "assistant", blocks(text("Done")), { turnId: "t1" }),
    ];
    act(() => {
      liveFeed().open();
    });
    expect(await screen.findByText("Done")).toBeDefined();
    // The held message the read starts after stays.
    expect(screen.getByText("Working")).toBeDefined();
    // Steps stored meanwhile leave the facts' settle time as it was, so the timeline reads too.
    await waitFor(() => {
      expect([reads.session, reads.timeline]).toEqual([2, 2]);
    });
    expect(pageTokens).toEqual([null, "m2"]);

    // A feed reconnecting after an event resumes after it, so its open reads nothing.
    sendLive(sessionChange({ part: "costs" }), "1");
    act(() => {
      liveFeed().open();
    });
    // A read would have arrived by now.
    await waitPastAnyRead();
    expect([reads.session, reads.timeline]).toEqual([2, 2]);
    expect(pageTokens).toEqual([null, "m2"]);
  },
);

test(
  "a running session's page stops showing it running 6 minutes after its last activity, with no read",
  RENDER_TIMEOUT,
  async () => {
    // Fake time still moves with real time, so the page's reads and the test's waits run.
    vi.useFakeTimers({ toFake: ["Date", "setTimeout", "clearTimeout"], shouldAdvanceTime: true });
    try {
      const activeAtMs = Date.now() - 4 * 60_000;
      const reads = countReads(runningDetail(activeAtMs, activeAtMs));
      renderPage(`/sessions/${SESSION_ID}`);
      expect(await screen.findByRole("tab", { name: /^Live tail.* running$/u })).toBeDefined();
      await waitFor(() => {
        expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
      });

      // Under 6 minutes after the last activity, however long the page took to load.
      await act(() => vi.advanceTimersByTimeAsync(95_000));
      expect(screen.getByRole("tab", { name: /^Live tail.* running$/u })).toBeDefined();
      await act(() => vi.advanceTimersByTimeAsync(25_000));
      expect(await screen.findByRole("tab", { name: "Live tail" })).toBeDefined();
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
    } finally {
      vi.useRealTimers();
    }
  },
);

test(
  "a transcript read whose answer names a next page reads that page after it",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    server.use(
      getMessagesMockHandler(({ request }) => {
        switch (new URL(request.url).searchParams.get("page_token")) {
          case "m1":
            return {
              items: [message("m2", "assistant", blocks(text("Working")), { turnId: "t1" })],
              next_page_token: "m2",
            };
          case "m2":
            return messagePage([
              message("m3", "user", blocks(text("Next prompt")), { turnId: "t2" }),
            ]);
          case null:
          default:
            return messagePage([message("m1", "user", blocks(text("Run it")), { turnId: "t1" })]);
        }
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Run it")).toBeDefined();

    // A pass writes past the page's limit, so the answer names a next page.
    sendLive(sessionChange({ part: "transcript", from: "m1" }), "1");
    expect(await screen.findByText("Next prompt")).toBeDefined();
    expect(screen.getByText("Working")).toBeDefined();
    // The held message the read starts after stays.
    expect(screen.getByText("Run it")).toBeDefined();
  },
);

test(
  "a transcript change drops the held messages after its place that the answer leaves out",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    let transcript = [
      message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
      message("m2", "assistant", blocks(text("Working")), { turnId: "t1" }),
    ];
    const pageTokens = answerTranscript(() => transcript);
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Working")).toBeDefined();

    // A pass hides m2, an OTel prompt a transcript line now stands for, and writes m3.
    transcript = [
      message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
      message("m3", "assistant", blocks(text("Done")), { turnId: "t1" }),
    ];
    sendLive(sessionChange({ part: "transcript", from: BEFORE_M2 }), "1");
    expect(await screen.findByText("Done")).toBeDefined();
    expect(screen.queryByText("Working")).toBeNull();
    expect(screen.getByText("Run it")).toBeDefined();
    expect(pageTokens).toEqual([null, BEFORE_M2]);
  },
);

test(
  "a transcript change inside the first of two held pages drops the second and reads the answer's next page",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    let isRewritten = false;
    server.use(
      getMessagesMockHandler(({ request }) => {
        switch (new URL(request.url).searchParams.get("page_token")) {
          case "m1":
            return {
              items: [message("m2", "assistant", blocks(text("Worked it out")), { turnId: "t1" })],
              next_page_token: "m2",
            };
          case "m2":
            return messagePage(
              isRewritten
                ? [message("m4", "assistant", blocks(text("Step four")), { turnId: "t1" })]
                : [message("m3", "assistant", blocks(text("Step three")), { turnId: "t1" })],
            );
          case null:
          default:
            return {
              items: [
                message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
                message("m2", "assistant", blocks(text("Working")), { turnId: "t1" }),
              ],
              next_page_token: "m2",
            };
        }
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Step three")).toBeDefined();

    // A pass rewrites m2, drops m3 and writes m4; its answer names a next page.
    isRewritten = true;
    sendLive(sessionChange({ part: "transcript", from: "m1" }), "1");
    expect(await screen.findByText("Step four")).toBeDefined();
    expect(screen.getByText("Worked it out")).toBeDefined();
    expect(screen.getByText("Run it")).toBeDefined();
    expect(screen.queryByText("Working")).toBeNull();
    expect(screen.queryByText("Step three")).toBeNull();
  },
);

test(
  "a read the feed asks while another runs waits while the tab is hidden, and runs once it shows",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    let transcript = [
      message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
      message("m2", "assistant", blocks(text("Working")), { turnId: "t1" }),
    ];
    const pageTokens: Array<string | null> = [];
    let nextHold: Promise<void> | null = null;
    server.use(
      getMessagesMockHandler(async ({ request }) => {
        const pageToken = new URL(request.url).searchParams.get("page_token");
        pageTokens.push(pageToken);
        const page = messagePage(
          transcript.filter((held) => pageToken === null || held.position > pageToken),
        );
        const hold = nextHold;
        nextHold = null;
        if (hold !== null) await hold;
        return page;
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Working")).toBeDefined();

    // A pass writes m3, and the read of it waits; another writes m4 meanwhile.
    const firstRead = holdAnswer();
    nextHold = firstRead.held;
    transcript = [
      ...transcript,
      message("m3", "assistant", blocks(text("Step three")), { turnId: "t1" }),
    ];
    sendLive(sessionChange({ part: "transcript", from: "m2" }), "1");
    await waitFor(() => {
      expect(nextHold).toBeNull();
    });
    transcript = [
      ...transcript,
      message("m4", "assistant", blocks(text("Step four")), { turnId: "t1" }),
    ];
    sendLive(sessionChange({ part: "transcript", from: "m3" }), "2");

    // The tab hides before the first read answers, so the read asked after it waits.
    setTabVisibility("hidden");
    firstRead.release();
    expect(await screen.findByText("Step three")).toBeDefined();
    // A read would have arrived by now.
    await waitPastAnyRead();
    expect(pageTokens).toEqual([null, "m2"]);

    setTabVisibility("visible");
    expect(await screen.findByText("Step four")).toBeDefined();
    expect(pageTokens).toEqual([null, "m2", "m3"]);
  },
);

test(
  "a settle whose facts answer after the tab hides reads the rest of the page once it shows",
  RENDER_TIMEOUT,
  async () => {
    const reads = countReads(sessionDetail({ id: SESSION_ID }));
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    await waitFor(() => {
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
    });

    // A settle stores the facts again, and their read answers once the tab has hidden.
    const facts = holdAnswer();
    let isFactsAsked = false;
    server.use(
      getGetSessionMockHandler(async () => {
        isFactsAsked = true;
        await facts.held;
        return sessionDetail({ id: SESSION_ID, settled_at: "2026-11-01T02:00:00Z" });
      }),
    );
    sendLive(sessionChange({ part: "facts" }), "1");
    await waitFor(() => {
      expect(isFactsAsked).toBe(true);
    });
    setTabVisibility("hidden");
    facts.release();
    // A read would have arrived by now.
    await waitPastAnyRead();
    expect([reads.timeline, reads.messages]).toEqual([1, 1]);

    setTabVisibility("visible");
    await waitFor(() => {
      expect([reads.timeline, reads.messages]).toEqual([2, 2]);
    });
  },
);

test(
  "a running session reads nothing again on a timer while its page stays open for two minutes",
  RENDER_TIMEOUT,
  async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      const activeAtMs = Date.now() - 60_000;
      const reads = countReads(runningDetail(activeAtMs, activeAtMs));
      renderPage(`/sessions/${SESSION_ID}`);
      expect(await screen.findByRole("tab", { name: /^Live tail.* running$/u })).toBeDefined();
      await waitFor(() => {
        expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
      });

      await advanceIntervals(120_000);
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
    } finally {
      vi.useRealTimers();
    }
  },
);

test(
  "a costs change reads the turn costs alone, and a facts change reads them with the facts",
  RENDER_TIMEOUT,
  async () => {
    const reads = countReads(sessionDetail({ id: SESSION_ID }));
    let turnCostReads = 0;
    server.use(
      getTurnCostsMockHandler(() => {
        turnCostReads += 1;
        return { items: [], coverage: [] };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=cost`);
    await waitFor(() => {
      expect(turnCostReads).toBe(1);
    });
    await waitFor(() => {
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
    });

    sendLive(sessionChange({ part: "costs" }), "1");
    await waitFor(() => {
      expect(turnCostReads).toBe(2);
    });
    // A read would have arrived by now.
    await waitPastAnyRead();
    expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });

    sendLive(sessionChange({ part: "facts" }), "2");
    await waitFor(() => {
      expect([reads.session, turnCostReads]).toEqual([2, 3]);
    });
  },
);

/** The facts of a running session, last active at `activeAtMs` and stored at `settledAtMs`. */
function runningDetail(activeAtMs: number, settledAtMs: number) {
  return sessionDetail({
    id: SESSION_ID,
    status: "unknown",
    end: null,
    last_activity_at: new Date(activeAtMs).toISOString(),
    settled_at: new Date(settledAtMs).toISOString(),
  });
}

test(
  "a transcript change while the list's re-read has failed reads nothing, and leaves that failure on screen",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    let isFirstPageFailing = false;
    let changedReads = 0;
    server.use(
      http.get(`*${getMessagesUrl(SESSION_ID)}`, ({ request }) => {
        if (new URL(request.url).searchParams.get("page_token") !== null) {
          changedReads += 1;
          return HttpResponse.json(
            messagePage([message("m2", "assistant", blocks(text("Working")), { turnId: "t1" })]),
          );
        }
        return isFirstPageFailing
          ? new HttpResponse("upstream failed", { status: 500 })
          : HttpResponse.json(
              messagePage([message("m1", "user", blocks(text("Run it")), { turnId: "t1" })]),
            );
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Run it")).toBeDefined();

    // A settle, whose re-read of the transcript fails.
    isFirstPageFailing = true;
    server.use(getGetSessionMockHandler(runningDetail(activeAtMs, activeAtMs + 10_000)));
    refocus();
    expect(await screen.findByRole("button", { name: REFRESH_WARNING })).toBeDefined();

    // The read of the changed messages waits for the list to read again rather than paper over
    // its error.
    sendLive(sessionChange({ part: "transcript", from: "m1" }), "1");
    // A read would have arrived by now.
    await waitPastAnyRead();
    expect(screen.getByRole("button", { name: REFRESH_WARNING })).toBeDefined();
    expect(changedReads).toBe(0);
  },
);

test(
  "a transcript change during the list's own read reads from its place once that read ends",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    let reply = "Old reply";
    let nextHold: Promise<void> | null = null;
    const pageTokens: Array<string | null> = [];
    server.use(
      getMessagesMockHandler(async ({ request }) => {
        const pageToken = new URL(request.url).searchParams.get("page_token");
        pageTokens.push(pageToken);
        // The messages as they stood when the request arrived, however long its answer waits.
        const page = messagePage(
          [
            message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
            message("m2", "assistant", blocks(text(reply)), { turnId: "t1" }),
          ].filter((held) => pageToken === null || held.position > pageToken),
        );
        const hold = nextHold;
        nextHold = null;
        if (hold !== null) await hold;
        return page;
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Old reply")).toBeDefined();

    // A settle re-reads the whole transcript, and that read waits.
    const listRead = holdAnswer();
    nextHold = listRead.held;
    server.use(getGetSessionMockHandler(runningDetail(activeAtMs, activeAtMs + 10_000)));
    refocus();
    await waitFor(() => {
      expect(nextHold).toBeNull();
    });

    // A pass rewrites the reply after the re-read began, so that read misses it.
    reply = "New reply";
    sendLive(sessionChange({ part: "transcript", from: "m1" }), "1");
    listRead.release();
    expect(await screen.findByText("New reply")).toBeDefined();
    expect(pageTokens).toEqual([null, null, "m1"]);
  },
);

test(
  "a transcript read that answers after a settle's re-read leaves the re-read's messages on screen",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    let reply = "Old reply";
    let nextHold: Promise<void> | null = null;
    const changedAnswer = holdAnswer();
    server.use(
      getMessagesMockHandler(async ({ request }) => {
        const replyMessage = message("m2", "assistant", blocks(text(reply)), { turnId: "t1" });
        if (new URL(request.url).searchParams.get("page_token") === null) {
          return messagePage([
            message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
            replyMessage,
          ]);
        }
        // The messages as they stood when the request arrived, however long its answer waits.
        const hold = nextHold;
        nextHold = null;
        if (hold !== null) await hold;
        return messagePage([replyMessage]);
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Old reply")).toBeDefined();

    // A pass writes the reply, and the read of it waits.
    nextHold = changedAnswer.held;
    sendLive(sessionChange({ part: "transcript", from: "m1" }), "1");
    await waitFor(() => {
      expect(nextHold).toBeNull();
    });

    // A settle re-reads the transcript, which holds a newer reply, before that answer lands.
    reply = "New reply";
    server.use(getGetSessionMockHandler(runningDetail(activeAtMs, activeAtMs + 10_000)));
    refocus();
    expect(await screen.findByText("New reply")).toBeDefined();
    changedAnswer.release();
    // The held answer would have landed by now.
    await waitPastAnyRead();
    expect(screen.getByText("New reply")).toBeDefined();
    expect(screen.queryByText("Old reply")).toBeNull();
  },
);

test(
  "a transcript read that fails says so over the transcript, and its retry reads from the same place",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    let isChangedFailing = false;
    let transcript = [
      message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
      message("m2", "assistant", blocks(text("Working")), { turnId: "t1" }),
    ];
    const pageTokens: Array<string | null> = [];
    server.use(
      http.get(`*${getMessagesUrl(SESSION_ID)}`, ({ request }) => {
        const pageToken = new URL(request.url).searchParams.get("page_token");
        pageTokens.push(pageToken);
        if (pageToken !== null && isChangedFailing) {
          return new HttpResponse("upstream failed", { status: 500 });
        }
        return HttpResponse.json(
          messagePage(transcript.filter((held) => pageToken === null || held.position > pageToken)),
        );
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Working")).toBeDefined();

    // The agent writes a message, whose read fails.
    isChangedFailing = true;
    transcript = [
      ...transcript,
      message("m3", "assistant", blocks(text("Done")), { turnId: "t1" }),
    ];
    sendLive(sessionChange({ part: "transcript", from: "m2" }), "1");
    // The warning's tip holds its Retry.
    fireEvent.click(await screen.findByRole("button", { name: REFRESH_WARNING }));
    expect(screen.getByText("Working")).toBeDefined();

    isChangedFailing = false;
    fireEvent.click(await screen.findByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Done")).toBeDefined();
    expect(screen.queryByRole("button", { name: REFRESH_WARNING })).toBeNull();
    expect(new Set(pageTokens.filter((pageToken) => pageToken !== null))).toEqual(new Set(["m2"]));
  },
);

test(
  "a transcript read that answers after a settle's re-read failed leaves the failure on screen",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    let isFirstPageFailing = false;
    let nextHold: Promise<void> | null = null;
    const changedAnswer = holdAnswer();
    server.use(
      http.get(`*${getMessagesUrl(SESSION_ID)}`, async ({ request }) => {
        if (new URL(request.url).searchParams.get("page_token") === null) {
          return isFirstPageFailing
            ? new HttpResponse("upstream failed", { status: 500 })
            : HttpResponse.json(
                messagePage([message("m1", "user", blocks(text("Run it")), { turnId: "t1" })]),
              );
        }
        const hold = nextHold;
        nextHold = null;
        if (hold !== null) await hold;
        return HttpResponse.json(
          messagePage([message("m2", "assistant", blocks(text("Working")), { turnId: "t1" })]),
        );
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Run it")).toBeDefined();

    // A pass writes a message, and the read of it waits.
    nextHold = changedAnswer.held;
    sendLive(sessionChange({ part: "transcript", from: "m1" }), "1");
    await waitFor(() => {
      expect(nextHold).toBeNull();
    });

    // A settle's re-read of the transcript fails before that answer lands.
    isFirstPageFailing = true;
    server.use(getGetSessionMockHandler(runningDetail(activeAtMs, activeAtMs + 10_000)));
    refocus();
    expect(await screen.findByRole("button", { name: REFRESH_WARNING })).toBeDefined();
    changedAnswer.release();
    // The held answer would have landed by now.
    await waitPastAnyRead();
    expect(screen.getByRole("button", { name: REFRESH_WARNING })).toBeDefined();
  },
);

test(
  "a transcript whose read of its changed messages failed drops that failure once a settle reads it again",
  RENDER_TIMEOUT,
  async () => {
    const activeAtMs = Date.now() - 60_000;
    countReads(runningDetail(activeAtMs, activeAtMs));
    let isChangedFailing = false;
    server.use(
      http.get(`*${getMessagesUrl(SESSION_ID)}`, ({ request }) => {
        if (new URL(request.url).searchParams.get("page_token") === null) {
          return HttpResponse.json(
            messagePage([
              message("m1", "user", blocks(text("Run it")), { turnId: "t1" }),
              message("m2", "assistant", blocks(text("Working")), { turnId: "t1" }),
            ]),
          );
        }
        return isChangedFailing
          ? new HttpResponse("upstream failed", { status: 500 })
          : HttpResponse.json(messagePage([]));
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Working")).toBeDefined();

    isChangedFailing = true;
    sendLive(sessionChange({ part: "transcript", from: "m1" }), "1");
    expect(await screen.findByRole("button", { name: REFRESH_WARNING })).toBeDefined();

    // The session ends and settles, so its transcript reads again.
    const end = new Date().toISOString();
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          status: "ok",
          end,
          last_activity_at: end,
          settled_at: new Date(Date.now() + 1000).toISOString(),
        }),
      ),
    );
    sendLive(sessionChange({ part: "facts" }), "2");
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: REFRESH_WARNING })).toBeNull();
    });
    expect(screen.getByText("Working")).toBeDefined();
  },
);

test(
  "a settle that lands while a later page is still loading reads the list again from its first page",
  RENDER_TIMEOUT,
  async () => {
    const finished = (settledAt: string) =>
      sessionDetail({
        id: SESSION_ID,
        status: "ok",
        end: "2026-11-01T01:19:00Z",
        last_activity_at: "2026-11-01T01:19:00Z",
        settled_at: settledAt,
      });
    let firstPage = "Before settle";
    server.use(
      getGetSessionMockHandler(finished("2026-11-01T01:20:00Z")),
      getMessagesMockHandler(async ({ request }): Promise<MessagePage> => {
        if (new URL(request.url).searchParams.get("page_token") === "page-2") {
          await delay("infinite");
        }
        return {
          items: [message("m1", "user", blocks(text(firstPage)), { turnId: "t1" })],
          next_page_token: "page-2",
        };
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);
    expect(await screen.findByText("Before settle")).toBeDefined();

    // The session settles again while its second page is still loading.
    firstPage = "After settle";
    server.use(getGetSessionMockHandler(finished("2026-11-01T02:00:00Z")));
    refocus();
    expect(await screen.findByText("After settle")).toBeDefined();
  },
);

test(
  "a running session that ends reads its facts when they change, and its steps and messages once they show the settle",
  RENDER_TIMEOUT,
  async () => {
    const reads = countReads(
      sessionDetail({
        id: SESSION_ID,
        status: "unknown",
        end: null,
        last_activity_at: new Date(Date.now() - 60_000).toISOString(),
      }),
    );
    renderPage(`/sessions/${SESSION_ID}`);
    expect(await screen.findByRole("tab", { name: /^Live tail.* running$/u })).toBeDefined();
    await waitFor(() => {
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
    });

    // The session ends and settles.
    const end = new Date().toISOString();
    server.use(
      getGetSessionMockHandler(() => {
        reads.session += 1;
        return sessionDetail({
          id: SESSION_ID,
          status: "ok",
          end,
          last_activity_at: end,
          settled_at: new Date(Date.now() + 1000).toISOString(),
        });
      }),
    );
    sendLive(sessionChange({ part: "facts" }), "1");
    await waitFor(() => {
      expect([reads.session, reads.timeline, reads.messages]).toEqual([2, 2, 2]);
    });
    expect(await screen.findByRole("tab", { name: "Live tail" })).toBeDefined();
    // A further read would have arrived by now.
    await waitPastAnyRead();
    expect([reads.session, reads.timeline, reads.messages]).toEqual([2, 2, 2]);
  },
);

test(
  "opening a session whose hover prefetch has completed reads only what the hover didn't",
  RENDER_TIMEOUT,
  async () => {
    const reads = countReads(sessionDetail({ id: SESSION_ID }));
    const router = renderPage("/settings");
    await act(async () => {
      await router.preloadRoute({
        to: "/sessions/$sessionId",
        params: { sessionId: SESSION_ID },
        search: { tab: "timeline" },
      });
    });
    await waitFor(() => {
      expect(reads).toEqual({ session: 1, timeline: 0, messages: 0 });
    });

    await act(async () => {
      await router.navigate({
        to: "/sessions/$sessionId",
        params: { sessionId: SESSION_ID },
        search: { tab: "timeline" },
      });
    });
    await screen.findByRole("tree", { name: "Steps" });
    // A read the page's mount started would have arrived by now.
    await waitPastAnyRead();
    expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
  },
);

test(
  "a page opened from a hover's facts reads its steps and messages again when a settle shows on focus",
  RENDER_TIMEOUT,
  async () => {
    const finished = sessionDetail({
      id: SESSION_ID,
      status: "ok",
      end: "2026-11-01T01:19:00Z",
      last_activity_at: "2026-11-01T01:19:00Z",
    });
    const reads = countReads(finished);
    const router = renderPage("/settings");
    await act(async () => {
      await router.preloadRoute({
        to: "/sessions/$sessionId",
        params: { sessionId: SESSION_ID },
        search: { tab: "timeline" },
      });
    });
    await act(async () => {
      await router.navigate({
        to: "/sessions/$sessionId",
        params: { sessionId: SESSION_ID },
        search: { tab: "timeline" },
      });
    });
    await screen.findByRole("tree", { name: "Steps" });
    await waitFor(() => {
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
    });

    server.use(
      getGetSessionMockHandler({
        ...finished,
        session: { ...finished.session, settled_at: "2026-11-02T01:00:00Z" },
      }),
    );
    refocus();
    await waitFor(() => {
      expect([reads.timeline, reads.messages]).toEqual([2, 2]);
    });
  },
);

test(
  "a session idle with no end reads nothing on a timer, and its steps once a facts change shows a settle",
  RENDER_TIMEOUT,
  async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    try {
      const idle = (lastActivityMs: number) =>
        sessionDetail({
          id: SESSION_ID,
          status: "unknown",
          end: null,
          last_activity_at: new Date(lastActivityMs).toISOString(),
          settled_at: new Date(lastActivityMs + 60_000).toISOString(),
        });
      const reads = countReads(idle(Date.now() - 600_000));
      renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
      await screen.findByRole("tree", { name: "Steps" });
      await waitFor(() => {
        expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });
      });

      await advanceIntervals(120_000);
      expect(reads).toEqual({ session: 1, timeline: 1, messages: 1 });

      // The agent resumes, and its session settles.
      server.use(
        getGetSessionMockHandler(() => {
          reads.session += 1;
          return idle(Date.now());
        }),
      );
      sendLive(sessionChange({ part: "facts" }), "1");
      await waitFor(() => {
        expect([reads.session, reads.timeline, reads.messages]).toEqual([2, 2, 2]);
      });
    } finally {
      vi.useRealTimers();
    }
  },
);

/** Hovers `trigger`, so its tooltip opens. */
function hover(trigger: HTMLElement) {
  fireEvent.pointerEnter(trigger, { pointerType: "mouse" });
  fireEvent.mouseEnter(trigger);
  fireEvent.mouseMove(trigger);
}

const NEWER_ID = "c".repeat(32);
const OLDER_ID = "0".repeat(32);

/**
 * The roots the Sessions list holds around the session that starts at 01:00, newest first: the
 * newest an hour after the newer one, which starts an hour after the session; the older one, which
 * starts in the same instant and sorts under it by id; and one an hour before them.
 */
const ROOTS = [
  listItem({ id: "f".repeat(32), start: "2026-11-01T03:00:00Z" }),
  listItem({ id: NEWER_ID, start: "2026-11-01T02:00:00Z" }),
  listItem({ id: SESSION_ID, start: "2026-11-01T01:00:00Z" }),
  listItem({ id: OLDER_ID, start: "2026-11-01T01:00:00Z" }),
  listItem({ id: "d".repeat(32), start: "2026-11-01T00:00:00Z" }),
];

/**
 * Answers the Sessions list's reads from `ROOTS` as the API does: the roots that start from `from`
 * up to `to`, excluded, newest first and at most `limit` of them. A read of background runs finds
 * none.
 */
function answerAdjacentReads() {
  server.use(
    getListSessionsMockHandler(({ request }) => {
      const params = new URL(request.url).searchParams;
      expect(params.get("background")).toBeNull();
      expect(params.get("sort")).toBe("started");
      expect(params.get("direction")).toBe("desc");
      expect(params.get("running_first")).toBe("false");
      if (params.get("origin") !== "person") return sessionPage([]);
      const fromMs = Date.parse(params.get("from") ?? "");
      const toMs = Date.parse(params.get("to") ?? "");
      const listed = ROOTS.filter((root) => {
        const startMs = Date.parse(root.session.start);
        return fromMs <= startMs && startMs < toMs;
      });
      return sessionPage(listed.slice(0, Number(params.get("limit"))));
    }),
  );
}

test.each([
  { key: "[", sessionId: NEWER_ID },
  { key: "]", sessionId: OLDER_ID },
])(
  "the arrows open the newer and older sessions in the list's order, and $key follows its arrow",
  RENDER_TIMEOUT,
  async ({ key, sessionId }) => {
    answerAdjacentReads();
    const router = renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const newer = await screen.findByRole("link", { name: "Newer session" });
    expect(newer.getAttribute("href")).toBe(`/sessions/${NEWER_ID}?tab=timeline`);
    const older = await screen.findByRole("link", { name: "Older session" });
    expect(older.getAttribute("href")).toBe(`/sessions/${OLDER_ID}?tab=timeline`);

    fireEvent.keyDown(document.body, { key });
    await waitFor(() => expect(router.state.location.pathname).toBe(`/sessions/${sessionId}`));
  },
);

test.each(["claude-code", "codex"])(
  "a %s fork links to its original by name outside its tree",
  RENDER_TIMEOUT,
  async (harness) => {
    answerAdjacentReads();
    server.use(
      getGetSessionMockHandler({
        ...sessionDetail({
          id: SESSION_ID,
          harness,
          parent_session_id: PARENT_ID,
          relation: "fork",
        }),
        fork_parent: { title: "Check the CSV export", first_prompt: null },
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    expect(
      (await screen.findByRole("link", { name: "Check the CSV export" })).getAttribute("href"),
    ).toBe(`/sessions/${PARENT_ID}`);
  },
);

test("a fork that roots its own tree steps through the Sessions list", RENDER_TIMEOUT, async () => {
  answerAdjacentReads();
  server.use(
    getGetSessionMockHandler(
      sessionDetail({ id: SESSION_ID, parent_session_id: PARENT_ID, relation: "fork" }),
    ),
  );
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  const newer = await screen.findByRole("link", { name: "Newer session" });
  const original = await screen.findByText(PARENT_ID.slice(0, 12));
  expect(original.closest("a")).toBeNull();
  expect(newer.getAttribute("href")).toBe(`/sessions/${NEWER_ID}?tab=timeline`);
  expect(screen.getByRole("link", { name: "Older session" }).getAttribute("href")).toBe(
    `/sessions/${OLDER_ID}?tab=timeline`,
  );
});

test(
  "an arrow whose read is still pending claims no session is missing",
  RENDER_TIMEOUT,
  async () => {
    // The reads wait for `answer`, which the test calls once it has checked the pending arrow, so no
    // request is left open when the page unmounts.
    let answer = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    server.use(
      getListSessionsMockHandler(async () => {
        await answered;
        return sessionPage([]);
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const newer = await screen.findByRole("button", { name: "Newer session" });
    expect(newer.getAttribute("aria-disabled")).toBe("true");
    hover(newer);
    expect(await screen.findByText(/^Newer session/u)).toBeDefined();
    expect(screen.queryByText(/within a day/u)).toBeNull();

    answer();
    expect(await screen.findByText(/^No newer session within a day/u)).toBeDefined();
  },
);

test(
  "a root at the top of the list has no newer session within a day",
  RENDER_TIMEOUT,
  async () => {
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const newer = await screen.findByRole("button", { name: "Newer session" });
    hover(newer);
    expect(await screen.findByText(/^No newer session within a day/u)).toBeDefined();
  },
);

test(
  "a subagent's arrows open its siblings under the same parent in its tree",
  RENDER_TIMEOUT,
  async () => {
    const before = "e".repeat(32);
    const node = (id: string, treeParentId: string, parentId: string | null) => ({
      session: sessionSummary({ id, parent_session_id: parentId, root_session_id: PARENT_ID }),
      tree: treeRollup({}),
      tree_parent_session_id: treeParentId,
    });
    server.use(
      getGetSessionMockHandler({
        ...sessionDetail({
          id: SESSION_ID,
          parent_session_id: PARENT_ID,
          root_session_id: PARENT_ID,
        }),
        root_tree: {
          root_session_id: PARENT_ID,
          nodes: [
            {
              session: sessionSummary({ id: PARENT_ID }),
              tree: treeRollup({}),
              tree_parent_session_id: null,
            },
            // A sibling the tree places under the parent, though its own row names no parent.
            node(before, PARENT_ID, null),
            // The sibling's own subagent, listed between the two siblings.
            node("g".repeat(32), before, before),
            node(SESSION_ID, PARENT_ID, PARENT_ID),
          ],
        },
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const previous = await screen.findByRole("link", { name: "Previous subagent" });
    expect(previous.getAttribute("href")).toBe(`/sessions/${before}?tab=timeline`);
    const next = screen.getByRole("button", { name: "Next subagent" });
    expect(next.getAttribute("aria-disabled")).toBe("true");
    hover(next);
    expect(await screen.findByText(/^No next subagent\s*$/u)).toBeDefined();
  },
);

test.each([
  { key: "1", tab: "conversation", search: {} },
  { key: "2", tab: "timeline", search: { tab: "timeline" } },
  { key: "3", tab: "tail", search: { tab: "tail" } },
  { key: "4", tab: "statistics", search: { tab: "statistics" } },
  { key: "5", tab: "cost", search: { tab: "cost" } },
  { key: "6", tab: "tree", search: { tab: "tree" } },
  { key: "7", tab: "flame", search: { tab: "flame" } },
])("the $key key picks the $tab tab", RENDER_TIMEOUT, async ({ key, search }) => {
  // Each starts on another tab, so the key has a tab to leave.
  const router = renderPage(`/sessions/${SESSION_ID}?tab=${key === "6" ? "statistics" : "tree"}`);
  await screen.findByRole("tab", { name: "Statistics" });

  fireEvent.keyDown(document.body, { key });
  await waitFor(() => expect(router.state.location.search).toEqual(search));
});

test("the timeline's key footer names the keys that pick the tabs", RENDER_TIMEOUT, async () => {
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  expect((await screen.findByText(/next error/u)).textContent).toMatch(/ 1–6 tabs$/u);
});

test(
  "with single-key shortcuts off, the timeline's key footer names no tab keys",
  RENDER_TIMEOUT,
  async () => {
    setAppearance({ hasSingleKeyShortcuts: false });
    onTestFinished(() => setAppearance({ hasSingleKeyShortcuts: true }));
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    expect((await screen.findByText(/next error/u)).textContent).toMatch(/ next error$/u);
  },
);

test(
  "page-level j enters the timeline while search and button focus keep their keys",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const matchMedia = globalThis.matchMedia.bind(globalThis);
    const narrow = matchMedia("(max-width: 1100px)");
    vi.spyOn(narrow, "matches", "get").mockReturnValue(false);
    vi.spyOn(globalThis, "matchMedia").mockImplementation((query) =>
      query === narrow.media ? narrow : matchMedia(query),
    );
    server.use(getTimelineMockHandler({ items: TAIL_STEPS, next_page_token: null }));
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    const rows = await within(tree).findAllByRole("treeitem");
    document.body.focus();
    fireEvent.keyDown(document.body, { key: "j" });
    expect(document.activeElement).toBe(tree);
    await waitFor(() => expect(tree.getAttribute("aria-activedescendant")).toBe(rows[0]?.id));
    const search = screen.getByRole("searchbox", { name: "Find a step" });
    search.focus();
    fireEvent.keyDown(search, { key: "j" });
    expect(document.activeElement).toBe(search);
    const fold = screen.getByRole("button", { name: "Fold every step" });
    fold.focus();
    fireEvent.keyDown(fold, { key: "k" });
    expect(document.activeElement).toBe(fold);
    expect(tree.getAttribute("aria-activedescendant")).toBe(rows[0]?.id);
  },
);

test("six primary tabs include a keyboard-accessible Tree tab", RENDER_TIMEOUT, async () => {
  const router = renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
  await screen.findByRole("tab", { name: "Statistics" });
  expect(screen.getAllByRole("tab")).toHaveLength(6);
  fireEvent.click(screen.getByRole("tab", { name: "Tree" }));
  await waitFor(() => expect(router.state.location.search).toEqual({ tab: "tree" }));
});

test(
  "a run of harness lines folds into one row that opens to every line",
  RENDER_TIMEOUT,
  async () => {
    const injected = (id: string) => ({
      ...message(id, "user", blocks(text(`<system-reminder> ${id}`)), { turnId: "t1" }),
      is_injected: true,
    });
    server.use(
      getMessagesMockHandler(
        messagePage([
          message("p", "user", blocks(text("Fix the test")), { turnId: "t1" }),
          injected("one"),
          injected("two"),
          injected("three"),
        ]),
      ),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=conversation`);

    const run = await screen.findByText("3 harness lines");
    expect(screen.queryByText("<system-reminder> two")).toBeNull();
    fireEvent.click(run);
    expect(await screen.findByText("<system-reminder> two")).toBeDefined();
    expect(screen.getByText("<system-reminder> three")).toBeDefined();
  },
);

test(
  "the Git track marks each commit and pull request, and a commit selects its call",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          artifacts: [
            {
              kind: "pull_request",
              role: "opened" as const,
              repository: "acme/notes",
              number: 72,
              title: null,
              url: "https://example.com/acme/notes/pull/72",
              first_seen_at: "2026-11-01T01:01:00Z",
              last_seen_at: "2026-11-01T01:01:00Z",
            },
          ],
        }),
      ),
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 120 }),
          step(
            "commit",
            { ...BASH, shell_stages: [{ program: "git", subcommand: "commit" }] },
            { turnId: "t1", startSecond: 30 },
          ),
        ],
        next_page_token: null,
      }),
    );
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    expect(await screen.findByText("1 commit, 1 PR")).toBeDefined();
    const pullRequest = screen.getByRole("link", {
      name: "Pull request acme/notes #72 at +1 m 00 s",
    });
    expect(pullRequest.getAttribute("href")).toBe("https://example.com/acme/notes/pull/72");
    fireEvent.click(screen.getByRole("button", { name: /^Commit/u }));
    const selected = screen.getByRole("region", { name: "Selected step" });
    expect(within(selected).getByRole("heading").textContent).toBe("Bash");

    // A commit folded away unfolds its turn when its mark is clicked.
    fireEvent.click(screen.getByRole("button", { name: "Fold every step" }));
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /^Commit/u }));
    const unfolded = await screen.findByRole("region", { name: "Selected step" });
    expect(within(unfolded).getByRole("heading").textContent).toBe("Bash");
  },
);

test(
  "a jump to a step the filter hides doesn't scroll to it once the filter is off",
  RENDER_TIMEOUT,
  async () => {
    const commit = { ...BASH, shell_stages: [{ program: "git", subcommand: "commit" }] };
    server.use(
      getTimelineMockHandler({
        items: Array.from({ length: 300 }, (_, index) =>
          step(`s${String(index)}`, index === 250 ? commit : BASH, {
            startSecond: index,
            status: index === 0 ? "error" : "ok",
          }),
        ),
        next_page_token: null,
      }),
    );
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    // The steps' list scrolls only as far as its rows reach.
    vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(300 * 32);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const tree = await screen.findByRole("tree", { name: "Steps" });
    const show = screen.getByRole("group", { name: "Show" });
    fireEvent.click(within(show).getByRole("button", { name: /^Failed/u }));
    fireEvent.click(screen.getByRole("button", { name: /^Commit/u }));
    fireEvent.click(await within(tree).findByRole("treeitem", { name: /git status/u }));
    fireEvent.click(within(show).getByRole("button", { name: /^All/u }));

    await waitFor(() => {
      expect(within(tree).getAllByRole("treeitem").length).toBeGreaterThan(1);
    });
    expect(tree.scrollTop).toBe(0);
  },
);

test(
  "a click on the overview strip selects the step of that lane under it",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(sessionDetail({ id: SESSION_ID, end: "2026-11-01T01:01:00Z" })),
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 60 }),
          step("bash", BASH, { turnId: "t1", startSecond: 0, durationSeconds: 10 }),
          step(
            "grep",
            { ...BASH, name: "Grep", shell_stages: [] },
            {
              turnId: "t1",
              startSecond: 30,
              durationSeconds: 10,
            },
          ),
        ],
        next_page_token: null,
      }),
    );
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });

    // The strip spans 1,000 px from 300 px across 60 s, so a click at 850 px lands at 33 s and one
    // at 400 px at 6 s.
    const lane = document.querySelector<HTMLElement>('[data-lane="1"]');
    if (lane === null) throw new Error("no second lane drawn");
    vi.spyOn(lane, "getBoundingClientRect").mockReturnValue(new DOMRect(300, 0, 1000, 6));
    const selectedHeading = () =>
      within(screen.getByRole("region", { name: "Selected step" })).getByRole("heading")
        .textContent;
    fireEvent.click(lane, { clientX: 850 });
    expect(selectedHeading()).toBe("Grep");
    fireEvent.click(lane, { clientX: 400 });
    expect(selectedHeading()).toBe("Bash");
  },
);

test(
  "the Context window track names the peak against the model's window",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getGetSessionMockHandler(sessionDetail({ id: SESSION_ID, context_window_tokens: 200_000 })),
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 60 }),
          step("llm", LLM_CALL, { turnId: "t1", startSecond: 1 }),
        ],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    expect(await screen.findByText("peak 85.0K of 200.0K")).toBeDefined();
  },
);

test(
  "Statistics groups the steps by name, most total time first, and by model on its switch",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 60 }),
          step("llm", LLM_CALL, { turnId: "t1", startSecond: 0, durationSeconds: 5 }),
          // The subagent's call spends the most time end to end, but most of it in the Bash call.
          step(
            "task",
            { ...BASH, name: "Task", tool_kind: "subagent", shell_stages: [] },
            { turnId: "t1", startSecond: 5, durationSeconds: 30 },
          ),
          step("bash", BASH, {
            turnId: "t1",
            parentId: "task",
            startSecond: 10,
            durationSeconds: 20,
          }),
        ],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=statistics`);

    const table = await screen.findByRole("table", { name: "Steps" });
    const names = () =>
      within(table.querySelector("tbody") ?? table)
        .getAllByRole("row")
        .map((row) => within(row).getAllByRole("cell")[0]?.textContent);
    expect(names()).toEqual(["Task", "Bash", "Opus 4"]);
    fireEvent.click(screen.getByRole("button", { name: "Model" }));
    await waitFor(() => expect(names()).toEqual(["Opus 4"]));
  },
);

test.each([
  { action: "Show turn 2 in the timeline", id: "t2" },
  { action: "Show the first Bash step in the timeline", id: "first-bash" },
])("Statistics opens the exact step for $action", RENDER_TIMEOUT, async ({ action, id }) => {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
  server.use(
    getTimelineMockHandler({
      items: [
        step("t1", TURN, { durationSeconds: 30 }),
        step("first-bash", BASH, { turnId: "t1", startSecond: 1 }),
        step("t2", TURN, { startSecond: 60, durationSeconds: 30 }),
        step("second-bash", BASH, { turnId: "t2", startSecond: 61 }),
      ],
      next_page_token: null,
    }),
  );
  const router = renderPage(`/sessions/${SESSION_ID}?tab=statistics`);
  fireEvent.click(await screen.findByRole("button", { name: new RegExp(`^${action}`, "u") }));
  await waitFor(() => expect(router.state.location.search).toEqual({ tab: "timeline" }));
  const selected = await screen.findByRole("region", { name: "Selected step" });
  expect(within(selected).getByText(id)).toBeDefined();
});

/** A model call of `model` that cost `metered` nano-dollars. */
function costing(model: string, metered: number): StepDetail {
  return {
    ...LLM_CALL,
    requested_model: model,
    served_model: model,
    cost_estimated_nano_usd: { included: 0, overflow: 0, metered, unknown: 0 },
  };
}

test(
  "the Tokens and cost tab ranks the costliest calls and opens one in the timeline",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTurnCostsMockHandler({ items: [], coverage: [] }),
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { startSecond: 0, durationSeconds: 30 }),
          step("t2", TURN, { startSecond: 60, durationSeconds: 30 }),
          step("cheap", costing("claude-opus-4", 10_000_000), { turnId: "t1", startSecond: 1 }),
          step("dear", costing("claude-sonnet-4", 500_000_000), { turnId: "t1", startSecond: 5 }),
          step("mid", costing("claude-opus-4", 200_000_000), { turnId: "t2", startSecond: 61 }),
        ],
        next_page_token: null,
      }),
    );
    const router = renderPage(`/sessions/${SESSION_ID}?tab=cost`);

    const table = await screen.findByRole("table", { name: "Most expensive calls" });
    // The first row is the header; each cost, the total at API prices by default, reads with its
    // basis and billing split for screen readers.
    expect(
      tableRows(table)
        .slice(1)
        .map(([call, , , cost]) => [call, cost]),
    ).toEqual([
      ["Sonnet 4+5.0 s", "≈Total at API prices, $0.50, API $0.50"],
      ["Opus 4+1 m 01 s", "≈Total at API prices, $0.20, API $0.20"],
      ["Opus 4+1.0 s", "≈Total at API prices, $0.01, API $0.01"],
    ]);
    expect(screen.getByRole("heading", { name: "Context per model call" })).toBeDefined();
    expect(screen.getByRole("heading", { name: "Cost by turn" })).toBeDefined();

    fireEvent.click(within(table).getByRole("button", { name: "Show Sonnet 4 in the timeline" }));
    await waitFor(() => expect(router.state.location.search).toEqual({ tab: "timeline" }));
    const selected = await screen.findByRole("region", { name: "Selected step" });
    expect(within(selected).getByRole("heading").textContent).toBe("Sonnet 4");
  },
);

const TAIL_STEPS = [
  step("t1", TURN, { startSecond: 0, durationSeconds: 60 }),
  step("llm", costing("claude-opus-4", 250_000_000), { turnId: "t1", startSecond: 1 }),
  step("bash", BASH, { turnId: "t1", startSecond: 5 }),
  step("failed", { ...BASH, exit_code: 1 }, { turnId: "t1", startSecond: 9, status: "error" }),
];

test(
  "the Live tail lists a finished session's events, newest last, with no live state",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(getTimelineMockHandler({ items: TAIL_STEPS, next_page_token: null }));
    renderPage(`/sessions/${SESSION_ID}?tab=tail`);

    const list = await screen.findByRole("list", { name: "Events" });
    expect(
      within(list)
        .getAllByRole("button")
        .map((row) => row.textContent),
    ).toEqual([
      expect.stringMatching(/model.*Opus 4.*85\.0K in, 500 out, ≈\$0\.25/u),
      expect.stringMatching(/tool.*Bash.*git status/u),
      expect.stringMatching(/tool.*Bash.*git status/u),
    ]);
    expect(screen.getByRole("tab", { name: "Live tail" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Pause" })).toBeNull();
    expect(screen.getByText(/^ended /u)).toBeDefined();

    // A filter keeps what the timeline's keeps, and a row opens its step in the timeline.
    fireEvent.click(screen.getByRole("button", { name: "Failed" }));
    const failed = within(await screen.findByRole("list", { name: "Events" })).getByRole("button");
    fireEvent.click(failed);
    const selected = await screen.findByRole("region", { name: "Selected step" });
    expect(within(selected).getByRole("heading").textContent).toBe("Bash");
  },
);

test(
  "a running session's Live tail marks its tab, and Pause holds back the steps a re-read brings",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const activeAtMs = Date.now() - 60_000;
    server.use(
      getGetSessionMockHandler(runningDetail(activeAtMs, activeAtMs)),
      getTimelineMockHandler({ items: TAIL_STEPS, next_page_token: null }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=tail`);

    // The tab names the running session; the list is live until paused.
    expect(await screen.findByRole("tab", { name: /^Live tail.* running$/u })).toBeDefined();
    expect(screen.getByText("live")).toBeDefined();
    fireEvent.click(await screen.findByRole("button", { name: "Pause" }));

    // A settle brings a newer step, which the paused list holds back.
    server.use(
      getGetSessionMockHandler(runningDetail(activeAtMs, activeAtMs + 10_000)),
      getTimelineMockHandler({
        items: [...TAIL_STEPS, step("late", BASH, { turnId: "t1", startSecond: 30 })],
        next_page_token: null,
      }),
    );
    refocus();
    expect(await screen.findByText("paused, 1 newer event held back")).toBeDefined();
    const list = screen.getByRole("list", { name: "Events" });
    expect(within(list).getAllByRole("button")).toHaveLength(3);

    fireEvent.click(screen.getByRole("button", { name: "Resume" }));
    await waitFor(() => expect(within(list).getAllByRole("button")).toHaveLength(4));
  },
);

test(
  "a step opened from another tab stays selected when the Timeline tab is picked again",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(getTimelineMockHandler({ items: TAIL_STEPS, next_page_token: null }));
    renderPage(`/sessions/${SESSION_ID}?tab=tail`);

    fireEvent.click(
      within(await screen.findByRole("list", { name: "Events" })).getAllByRole("button")[0] ??
        document.body,
    );
    expect(await screen.findByRole("region", { name: "Selected step" })).toBeDefined();

    fireEvent.keyDown(document.body, { key: "4" });
    await screen.findByRole("table", { name: "Steps" });
    fireEvent.keyDown(document.body, { key: "2" });
    await screen.findByRole("tree", { name: "Steps" });
    // A tab keeps its own state while another shows.
    expect(await screen.findByRole("region", { name: "Selected step" })).toBeDefined();
  },
);

test(
  "a paused tail whose session finishes shows every step, and stays unpaused when the session runs again",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const activeAtMs = Date.now() - 60_000;
    server.use(
      getGetSessionMockHandler(runningDetail(activeAtMs, activeAtMs)),
      getTimelineMockHandler({ items: TAIL_STEPS, next_page_token: null }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=tail`);
    fireEvent.click(await screen.findByRole("button", { name: "Pause" }));

    // The session ends, and the settle that follows brings a newer step.
    server.use(
      getGetSessionMockHandler(
        sessionDetail({
          id: SESSION_ID,
          end: new Date(activeAtMs + 5000).toISOString(),
          settled_at: new Date(activeAtMs + 10_000).toISOString(),
        }),
      ),
      getTimelineMockHandler({
        items: [...TAIL_STEPS, step("late", BASH, { turnId: "t1", startSecond: 30 })],
        next_page_token: null,
      }),
    );
    refocus();
    expect(await screen.findByText(/^ended /u)).toBeDefined();
    expect(screen.queryByRole("button", { name: "Resume" })).toBeNull();
    const list = screen.getByRole("list", { name: "Events" });
    await waitFor(() => expect(within(list).getAllByRole("button")).toHaveLength(4));

    // The agent resumes: the tail is live again, and the old pause doesn't return.
    server.use(getGetSessionMockHandler(runningDetail(Date.now() - 1000, activeAtMs + 20_000)));
    refocus();
    expect(await screen.findByRole("button", { name: "Pause" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Resume" })).toBeNull();
  },
);

test(
  "pausing under a filter holds back only the steps that came after, whichever filter lists them",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const activeAtMs = Date.now() - 60_000;
    server.use(
      getGetSessionMockHandler(runningDetail(activeAtMs, activeAtMs)),
      getTimelineMockHandler({ items: TAIL_STEPS, next_page_token: null }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=tail`);
    fireEvent.click(await screen.findByRole("button", { name: "Model calls" }));
    fireEvent.click(await screen.findByRole("button", { name: "Pause" }));

    // The model call is the filtered list's newest step, but the tool calls after it were shown
    // before the pause, so listing every step again holds none back.
    fireEvent.click(screen.getByRole("button", { name: "All" }));
    const list = await screen.findByRole("list", { name: "Events" });
    await waitFor(() => expect(within(list).getAllByRole("button")).toHaveLength(3));
    expect(screen.getByText("paused, 0 newer events held back")).toBeDefined();
  },
);

test.each([LLM_CALL, BASH])(
  "canonical slow tags: $kind follows a served slow verdict despite a shorter display duration",
  RENDER_TIMEOUT,
  async (detail) => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({
        items: [
          {
            ...step("canonical-slow", detail, { durationSeconds: 1 }),
            slow: { day: "2026-10-31", threshold_ms: 1200, samples: 2345, is_slow: true },
          },
        ],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    const badge = within(tree).getByText("slow");
    expect(badge.querySelector("svg")).not.toBeNull();
    fireEvent.keyDown(tree, { key: "Home" });
    fireEvent.keyDown(tree, { key: "ArrowRight" });
    const inspector = screen.getByRole("region", { name: "Selected step" });
    const facts = within(inspector);
    expect(facts.getByText("Slow comparison").nextElementSibling?.textContent).toBe("Slow");
    expect(facts.getByText("p95 threshold").nextElementSibling?.textContent).toBe("1.20 s");
    expect(facts.getByText("Baseline samples").nextElementSibling?.textContent).toBe("2,345");
    expect(facts.getByText("Baseline day (UTC)").nextElementSibling?.textContent).toBe(
      "2026-10-31",
    );
  },
);

test.each([LLM_CALL, BASH])(
  "canonical slow tags: $kind preserves a known false verdict and zero threshold",
  RENDER_TIMEOUT,
  async (detail) => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({
        items: [
          {
            ...step("canonical-false", detail, { durationSeconds: 300 }),
            slow: { day: "2026-11-02", threshold_ms: 0, samples: 20, is_slow: false },
          },
        ],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    expect(within(tree).queryByText("slow")).toBeNull();
    fireEvent.keyDown(tree, { key: "Home" });
    fireEvent.keyDown(tree, { key: "ArrowRight" });
    const facts = within(screen.getByRole("region", { name: "Selected step" }));
    expect(facts.getByText("Slow comparison").nextElementSibling?.textContent).toBe(
      "At or below p95",
    );
    expect(facts.getByText("p95 threshold").nextElementSibling?.textContent).toBe("0 ms");
    expect(facts.getByText("Baseline samples").nextElementSibling?.textContent).toBe("20");
    expect(facts.getByText("Baseline day (UTC)").nextElementSibling?.textContent).toBe(
      "2026-11-02",
    );
  },
);

test.each([LLM_CALL, BASH, TURN])(
  "canonical slow tags: $kind keeps a missing classification distinct from a known verdict",
  RENDER_TIMEOUT,
  async (detail) => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({ items: [step("unclassified", detail)], next_page_token: null }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    expect(within(tree).queryByText("slow")).toBeNull();
    fireEvent.keyDown(tree, { key: "Home" });
    fireEvent.keyDown(tree, { key: "ArrowRight" });
    const facts = within(screen.getByRole("region", { name: "Selected step" }));
    if (detail.kind === "turn") {
      expect(facts.queryByText("Slow comparison")).toBeNull();
    } else {
      expect(facts.getByText("Slow comparison").nextElementSibling?.textContent).toBe(
        "Unavailable",
      );
    }
    expect(facts.queryByText("p95 threshold")).toBeNull();
    expect(facts.queryByText("Baseline samples")).toBeNull();
    expect(facts.queryByText("Baseline day (UTC)")).toBeNull();
  },
);

// Controls: the tabs, the Timeline's view and filters, the inspector and the adjacent sessions.

const READ_IDS = new Map([
  [SESSION_ID, "self"],
  [NEWER_ID, "newer"],
  [OLDER_ID, "older"],
]);

/**
 * Logs each read of the sessions API but the shell's, as `endpoint:session` (`list` for the Sessions list's), and
 * answers the Tokens and cost tab's read, which the other tests leave unanswered.
 */
function logReads() {
  const reads: string[] = [];
  server.use(
    http.get("*/api/v0/sessions*", ({ request }) => {
      const url = new URL(request.url);
      // The shell's own read of recent sessions isn't the page's.
      if (url.searchParams.get("origin") === "all") return;
      const [, , , , id, endpoint] = url.pathname.split("/");
      reads.push(id === undefined ? "list" : `${endpoint ?? "session"}:${READ_IDS.get(id) ?? id}`);
    }),
    getTurnCostsMockHandler({ items: [], coverage: [] }),
  );
  return reads;
}

/** Gives a read the last action started time to arrive, so a read it shouldn't cause shows. */
async function settle() {
  await act(async () => {
    await waitPastAnyRead();
  });
}

/** The reads a page makes on opening, whatever its tab: the facts with the tree, the timeline and the transcript, and both neighbours. */
const OPENING_READS = {
  list: 2,
  "messages:self": 1,
  "session:self": 1,
  "timeline:self": 1,
};

/** How many times each read of `reads` was made. */
function counted(reads: readonly string[]) {
  const counts: Record<string, number> = {};
  for (const read of reads) counts[read] = (counts[read] ?? 0) + 1;
  return counts;
}

function isTabSelected(name: string | RegExp) {
  return screen.getByRole("tab", { name }).getAttribute("aria-selected") === "true";
}

/** The step ids of the timeline's rows, top to bottom. */
function rowIds() {
  return within(screen.getByRole("tree", { name: "Steps" }))
    .getAllByRole("treeitem")
    .map((row) => row.getAttribute("data-step-id"));
}

const TAB_CHOICES = [
  { label: "Conversation", name: /^Conversation/u, tab: undefined },
  { label: "Timeline", name: /^Timeline/u, tab: "timeline" },
  { label: "Live tail", name: /^Live tail/u, tab: "tail" },
  { label: "Statistics", name: /^Statistics/u, tab: "statistics" },
  { label: "Tokens and cost", name: /^Tokens and cost/u, tab: "cost" },
  { label: "Tree", name: /^Tree/u, tab: "tree" },
] as const;

test.each(TAB_CHOICES)(
  "the $label tab lands in the URL when clicked, and a reload of that URL opens it",
  RENDER_TIMEOUT,
  async ({ name, tab }) => {
    const search = tab === undefined ? {} : { tab };
    logReads();
    // The Conversation tab is the default, so it starts from another tab; the rest from it.
    const router = renderPage(`/sessions/${SESSION_ID}${tab === undefined ? "?tab=tree" : ""}`);
    await screen.findByRole("tab", { name: "Statistics" });
    fireEvent.click(screen.getByRole("tab", { name }));
    await waitFor(() => expect(router.state.location.search).toEqual(search));
    // The URL changes before the deferred route content is back on screen.
    await waitFor(() => expect(isTabSelected(name)).toBe(true));
    expect(
      screen
        .getAllByRole("tab")
        .filter((candidate) => candidate.getAttribute("aria-selected") === "true"),
    ).toHaveLength(1);

    const { href } = router.state.location;
    cleanup();
    renderPage(href);
    await screen.findByRole("tab", { name: "Statistics" });
    expect(isTabSelected(name)).toBe(true);
    expect(screen.getByRole("tabpanel")).toBeDefined();
  },
);

test.each([`/sessions/${SESSION_ID}`, `/sessions/${SESSION_ID}?tab=bogus`])(
  "a missing or malformed tab opens the Conversation tab and leaves no tab in the URL: %s",
  RENDER_TIMEOUT,
  async (path) => {
    const router = renderPage(path);
    await screen.findByRole("tab", { name: "Statistics" });
    expect(isTabSelected(/^Conversation/u)).toBe(true);
    expect(router.state.location.search).toEqual({});
  },
);

test("the tab keys do nothing while a search box has the focus", RENDER_TIMEOUT, async () => {
  const router = renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
  const search = await screen.findByRole("searchbox", { name: "Find a step" });
  search.focus();
  fireEvent.keyDown(search, { key: "4" });
  await settle();
  expect(router.state.location.search).toEqual({ tab: "timeline" });
  expect(isTabSelected(/^Timeline/u)).toBe(true);
});

test("the browser's back and forward walk the tabs the reader picked", RENDER_TIMEOUT, async () => {
  const router = renderPage(`/sessions/${SESSION_ID}`);
  await screen.findByRole("tab", { name: "Statistics" });
  fireEvent.click(screen.getByRole("tab", { name: /^Timeline/u }));
  await waitFor(() => expect(router.state.location.search).toEqual({ tab: "timeline" }));
  fireEvent.click(screen.getByRole("tab", { name: "Statistics" }));
  await waitFor(() => expect(router.state.location.search).toEqual({ tab: "statistics" }));
  await screen.findByRole("table", { name: "Steps" });

  act(() => router.history.back());
  await waitFor(() => expect(router.state.location.search).toEqual({ tab: "timeline" }));
  expect(isTabSelected(/^Timeline/u)).toBe(true);
  expect(isTabSelected("Statistics")).toBe(false);
  await screen.findByRole("tree", { name: "Steps" });
  expect(screen.queryByRole("table", { name: "Steps" })).toBeNull();

  act(() => router.history.back());
  await waitFor(() => expect(router.state.location.search).toEqual({}));
  expect(isTabSelected(/^Conversation/u)).toBe(true);
  await waitFor(() => expect(screen.queryByRole("tree", { name: "Steps" })).toBeNull());

  act(() => router.history.forward());
  await waitFor(() => expect(router.state.location.search).toEqual({ tab: "timeline" }));
  expect(isTabSelected(/^Timeline/u)).toBe(true);
  await screen.findByRole("tree", { name: "Steps" });
});

test(
  "no tab reads again when opened, but Tokens and cost reads its turn costs once, on its first open",
  RENDER_TIMEOUT,
  async () => {
    const reads = logReads();
    renderPage(`/sessions/${SESSION_ID}`);
    await screen.findByRole("tab", { name: "Statistics" });
    await waitFor(() => expect(counted(reads)).toEqual(OPENING_READS));

    for (const name of [/^Timeline/u, /^Live tail/u, "Statistics", "Tree"]) {
      fireEvent.click(screen.getByRole("tab", { name }));
    }
    await settle();
    expect(counted(reads)).toEqual(OPENING_READS);

    fireEvent.click(screen.getByRole("tab", { name: /^Tokens and cost/u }));
    await waitFor(() => expect(counted(reads)).toEqual({ ...OPENING_READS, "turn-costs:self": 1 }));

    // Every tab again, the cost tab among them, reads nothing more.
    for (const name of [/^Conversation/u, /^Tokens and cost/u, /^Timeline/u, /^Tokens and cost/u]) {
      fireEvent.click(screen.getByRole("tab", { name }));
    }
    await settle();
    expect(counted(reads)).toEqual({ ...OPENING_READS, "turn-costs:self": 1 });
  },
);

test(
  "the Conversation's turn button opens the Timeline on that step without a read",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 30 }),
          step("t2", TURN, { startSecond: 60, durationSeconds: 30 }),
          step("second-bash", BASH, { turnId: "t2", startSecond: 61 }),
        ],
        next_page_token: null,
      }),
      getMessagesMockHandler(
        messagePage(
          ["t1", "t2"].map((turnId) =>
            message(`p-${turnId}`, "user", blocks(text(`Prompt of ${turnId}`)), { turnId }),
          ),
        ),
      ),
    );
    const reads = logReads();
    const router = renderPage(`/sessions/${SESSION_ID}`);
    const button = await screen.findByRole("button", { name: "Show turn 2 in the timeline" });
    await waitFor(() => expect(counted(reads)).toEqual(OPENING_READS));

    fireEvent.click(button);
    await waitFor(() => expect(router.state.location.search).toEqual({ tab: "timeline" }));
    const selected = await screen.findByRole("region", { name: "Selected step" });
    expect(within(selected).getByText("t2")).toBeDefined();
    expect(isTabSelected(/^Timeline/u)).toBe(true);
    await settle();
    expect(counted(reads)).toEqual(OPENING_READS);
  },
);

const FILTER_STEPS = [
  step("t1", TURN, { durationSeconds: 60 }),
  step("ok", BASH, { turnId: "t1", startSecond: 1 }),
  step("failed", { ...BASH, exit_code: 1 }, { turnId: "t1", startSecond: 5, status: "error" }),
  step("model", LLM_CALL, { turnId: "t1", startSecond: 9 }),
];
const SESSION_ROW = `session:${SESSION_ID}`;

test.each(["tree", "page"])(
  "e with the focus on the %s and no step selected finds the first failed step, not the last",
  RENDER_TIMEOUT,
  async (focused) => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(
      getTimelineMockHandler({
        items: [
          ...FILTER_STEPS,
          step(
            "failed-later",
            { ...BASH, exit_code: 2 },
            {
              turnId: "t1",
              startSecond: 20,
              status: "error",
            },
          ),
        ],
        next_page_token: null,
      }),
    );
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    if (focused === "tree") tree.focus();
    fireEvent.keyDown(focused === "tree" ? tree : document.body, { key: "e" });
    await waitFor(() => expect(tree.getAttribute("aria-activedescendant")).toMatch(/-failed$/u));
  },
);

test(
  "the Timeline view switch swaps the waterfall for the flame graph in the URL, and back, without a read",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(getTimelineMockHandler({ items: FILTER_STEPS, next_page_token: null }));
    const reads = logReads();
    const router = renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    await waitFor(() => expect(counted(reads)).toEqual(OPENING_READS));
    // The switch is drawn again with each view, so each read finds it anew.
    const pressed = (name: string) =>
      within(screen.getByRole("group", { name: "Timeline view" }))
        .getByRole("button", { name })
        .getAttribute("aria-pressed");
    expect([pressed("Waterfall"), pressed("Flame graph")]).toEqual(["true", "false"]);

    fireEvent.click(
      within(screen.getByRole("group", { name: "Timeline view" })).getByRole("button", {
        name: "Flame graph",
      }),
    );
    await waitFor(() => expect(router.state.location.search).toEqual({ tab: "flame" }));
    await waitFor(() =>
      expect([pressed("Waterfall"), pressed("Flame graph")]).toEqual(["false", "true"]),
    );
    expect(isTabSelected(/^Timeline/u)).toBe(true);
    // The flame graph has no rows to filter or find, and a frame for each step.
    expect(screen.queryByRole("tree", { name: "Steps" })).toBeNull();
    expect(screen.queryByRole("group", { name: "Show" })).toBeNull();
    expect(screen.queryByRole("searchbox", { name: "Find a step" })).toBeNull();
    expect(screen.getAllByRole("button", { name: /^Bash, / })).toHaveLength(2);

    // A reload of the flame graph's URL opens it.
    const { href } = router.state.location;
    cleanup();
    renderPage(href);
    await screen.findByRole("group", { name: "Timeline view" });
    expect(
      within(screen.getByRole("group", { name: "Timeline view" }))
        .getByRole("button", { name: "Flame graph" })
        .getAttribute("aria-pressed"),
    ).toBe("true");
    cleanup();

    renderPage(`/sessions/${SESSION_ID}?tab=flame`);
    fireEvent.click(
      within(await screen.findByRole("group", { name: "Timeline view" })).getByRole("button", {
        name: "Waterfall",
      }),
    );
    expect(await screen.findByRole("tree", { name: "Steps" })).toBeDefined();
  },
);

test(
  "on a wide screen the trace opens with no step selected, so the inspector takes no room",
  RENDER_TIMEOUT,
  async () => {
    const matchMedia = globalThis.matchMedia.bind(globalThis);
    vi.spyOn(globalThis, "matchMedia").mockImplementation((query) => {
      const list = matchMedia(query);
      if (query === "(width > 1100px)") vi.spyOn(list, "matches", "get").mockReturnValue(true);
      return list;
    });
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(getTimelineMockHandler({ items: FILTER_STEPS, next_page_token: null }));
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

    const trace = await screen.findByRole("region", { name: "Trace" });
    await settle();
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
    expect(trace.dataset["selection"]).toBe("false");
  },
);

test(
  "a flame graph zoom rescales the tracks with the ruler, so a commit and a compaction outside the frame leave them",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getTimelineMockHandler({
        items: [
          step("t1", TURN, { durationSeconds: 120 }),
          step(
            "commit",
            { ...BASH, shell_stages: [{ program: "git", subcommand: "commit" }] },
            { turnId: "t1", startSecond: 30 },
          ),
          step(
            "compact",
            {
              kind: "compaction",
              trigger: "auto",
              tokens_before: 72_000,
              tokens_after: 31_000,
              is_tokens_after_estimated: false,
            },
            { turnId: "t1", startSecond: 40 },
          ),
          step("late", LLM_CALL, { turnId: "t1", startSecond: 90, durationSeconds: 10 }),
        ],
        next_page_token: null,
      }),
    );
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=flame`);
    expect(await screen.findByRole("button", { name: /^Commit/u })).toBeDefined();
    expect(screen.getByText("compacted 72.0K → 31.0K")).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: /^Opus 4, /u }));

    await waitFor(() => expect(screen.queryByRole("button", { name: /^Commit/u })).toBeNull());
    expect(screen.queryByText("compacted 72.0K → 31.0K")).toBeNull();
  },
);

test(
  "the Timeline's filters cut its rows to the failed, model or tool steps, and All brings them all back, with no read or URL part",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(getTimelineMockHandler({ items: FILTER_STEPS, next_page_token: null }));
    const reads = logReads();
    const router = renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    await waitFor(() => expect(counted(reads)).toEqual(OPENING_READS));
    const show = screen.getByRole("group", { name: "Show" });
    const filterTo = (name: RegExp) => fireEvent.click(within(show).getByRole("button", { name }));
    expect(rowIds()).toEqual([SESSION_ROW, "t1", "ok", "failed", "model"]);

    filterTo(/^Failed 1$/u);
    expect(rowIds()).toEqual(["failed"]);
    filterTo(/^Model calls/u);
    expect(rowIds()).toEqual(["model"]);
    filterTo(/^Tools/u);
    expect(rowIds()).toEqual(["ok", "failed"]);
    filterTo(/^All/u);
    expect(rowIds()).toEqual([SESSION_ROW, "t1", "ok", "failed", "model"]);

    await settle();
    expect(counted(reads)).toEqual(OPENING_READS);
    expect(router.state.location.search).toEqual({ tab: "timeline" });
  },
);

test(
  "a filter that matches no step says so, and All lists the steps again",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    const show = screen.getByRole("group", { name: "Show" });

    fireEvent.click(within(show).getByRole("button", { name: /^Failed 0$/u }));
    expect(screen.getByText("No step matches this filter and search")).toBeDefined();
    expect(screen.queryAllByRole("treeitem")).toEqual([]);
    fireEvent.click(within(show).getByRole("button", { name: /^All/u }));
    expect(rowIds()).toEqual([SESSION_ROW, "t1", "t2", "t3"]);
  },
);

test(
  "Colour by switches the key and the bars between Kind and Duration, and cannot be switched off",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    server.use(getTimelineMockHandler({ items: FILTER_STEPS, next_page_token: null }));
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("tree", { name: "Steps" });
    const colour = screen.getByRole("group", { name: "Colour by" });
    const barOf = (id: string) =>
      screen
        .getByRole("tree", { name: "Steps" })
        .querySelector(`[data-step-id="${id}"] i[style*="--width"]`)?.className;
    const kindBar = barOf("ok");
    expect(screen.getByText("Model call")).toBeDefined();
    expect(screen.queryByText(/Shortest/u)).toBeNull();

    fireEvent.click(within(colour).getByRole("button", { name: "Duration" }));
    expect(screen.getByText(/Shortest/u)).toBeDefined();
    expect(screen.queryByText("Model call")).toBeNull();
    expect(barOf("ok")).not.toBe(kindBar);

    // The pressed choice stays pressed when clicked again.
    fireEvent.click(within(colour).getByRole("button", { name: "Duration" }));
    expect(
      within(colour).getByRole("button", { name: "Duration" }).getAttribute("aria-pressed"),
    ).toBe("true");
    fireEvent.click(within(colour).getByRole("button", { name: "Kind" }));
    expect(barOf("ok")).toBe(kindBar);
  },
);

test(
  "the inspector steps to the next and previous row, and closes by its button, Escape or a second click",
  RENDER_TIMEOUT,
  async () => {
    vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
    const copy = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
    server.use(getTimelineMockHandler({ items: FILTER_STEPS, next_page_token: null }));
    renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    const tree = await screen.findByRole("tree", { name: "Steps" });
    const inspector = () => within(screen.getByRole("region", { name: "Selected step" }));
    const button = (name: string) => inspector().getByRole("button", { name });
    const copiedId = async () => {
      fireEvent.click(button("Copy step ID"));
      await waitFor(() => expect(copy).toHaveBeenCalled());
      return copy.mock.lastCall?.[0];
    };

    // The session row opens first and has nothing before it.
    fireEvent.keyDown(tree, { key: "Home" });
    expect(inspector().getByRole("heading").textContent).toBe("Session");
    expect(button("Previous step").hasAttribute("disabled")).toBe(true);
    fireEvent.click(button("Next step"));
    expect(await copiedId()).toBe("t1");
    fireEvent.click(button("Next step"));
    expect(await copiedId()).toBe("ok");
    fireEvent.click(button("Previous step"));
    expect(await copiedId()).toBe("t1");
    fireEvent.click(button("Previous step"));
    expect(inspector().getByRole("heading").textContent).toBe("Session");

    fireEvent.keyDown(tree, { key: "End" });
    expect(await copiedId()).toBe("model");

    fireEvent.click(button("Close inspector"));
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
    fireEvent.keyDown(tree, { key: "Home" });
    fireEvent.keyDown(inspector().getByRole("heading"), { key: "Escape" });
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
    expect(document.activeElement).toBe(tree);
    fireEvent.click(tree.querySelector('[data-step-id="ok"]') ?? tree);
    expect(inspector().getByRole("button", { name: "Copy step ID" })).toBeDefined();
    fireEvent.click(within(tree).getByRole("treeitem", { selected: true }));
    expect(screen.queryByRole("region", { name: "Selected step" })).toBeNull();
  },
);

test("the inspector's Next step is disabled on the last row", RENDER_TIMEOUT, async () => {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(576);
  server.use(getTimelineMockHandler({ items: FILTER_STEPS, next_page_token: null }));
  renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
  fireEvent.keyDown(await screen.findByRole("tree", { name: "Steps" }), { key: "End" });

  const inspector = within(screen.getByRole("region", { name: "Selected step" }));
  expect(inspector.getByRole("button", { name: "Next step" }).hasAttribute("disabled")).toBe(true);
});

test(
  "[ and ] open the newer and older session once each, and back returns without reading it again",
  RENDER_TIMEOUT,
  async () => {
    answerAdjacentReads();
    const reads = logReads();
    const router = renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("link", { name: "Newer session" });
    await settle();
    expect(counted(reads)).toEqual(OPENING_READS);

    fireEvent.keyDown(document.body, { key: "[" });
    await waitFor(() => expect(router.state.location.pathname).toBe(`/sessions/${NEWER_ID}`));
    // The new session reads its three lists once each; the mock answers every id with the session
    // that starts at 01:00, so its neighbours' reads are the ones already cached.
    const afterNewer = {
      ...OPENING_READS,
      "messages:newer": 1,
      "session:newer": 1,
      "timeline:newer": 1,
    };
    await waitFor(() => expect(counted(reads)).toEqual(afterNewer));
    await settle();
    expect(counted(reads)).toEqual(afterNewer);

    // Back to the first session shows what it read before, still fresh.
    act(() => router.history.back());
    await waitFor(() => expect(router.state.location.pathname).toBe(`/sessions/${SESSION_ID}`));
    await settle();
    expect(counted(reads)).toEqual(afterNewer);
  },
);

test("an arrow in the header bar opens its session", RENDER_TIMEOUT, async () => {
  answerAdjacentReads();
  const router = renderPage(`/sessions/${SESSION_ID}?tab=timeline`);

  fireEvent.click(await screen.findByRole("link", { name: "Older session" }));
  await waitFor(() => expect(router.state.location.pathname).toBe(`/sessions/${OLDER_ID}`));
});

test(
  "[ and ] do nothing while a neighbour's read is pending or the list has no session there",
  RENDER_TIMEOUT,
  async () => {
    let answer = () => {};
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    server.use(
      getListSessionsMockHandler(async () => {
        await answered;
        return sessionPage([]);
      }),
    );
    const router = renderPage(`/sessions/${SESSION_ID}?tab=timeline`);
    await screen.findByRole("button", { name: "Newer session" });
    for (const key of ["[", "]"]) fireEvent.keyDown(document.body, { key });
    await settle();
    expect(router.state.location.pathname).toBe(`/sessions/${SESSION_ID}`);

    answer();
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Older session" })).toBeDefined(),
    );
    for (const key of ["[", "]"]) fireEvent.keyDown(document.body, { key });
    await settle();
    expect(router.state.location.pathname).toBe(`/sessions/${SESSION_ID}`);
    expect(router.state.location.search).toEqual({ tab: "timeline" });
  },
);

test(
  "the session saves as Markdown from its page and from the command palette",
  RENDER_TIMEOUT,
  async () => {
    const saved: string[] = [];
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function save(
      this: HTMLAnchorElement,
    ) {
      saved.push(new URL(this.href).pathname);
    });
    renderPage(`/sessions/${SESSION_ID}`);
    fireEvent.click(await screen.findByRole("button", { name: "Export Markdown" }));
    fireEvent.keyDown(document.body, { key: "k", ctrlKey: true });
    const query = await screen.findByRole("combobox", { name: "Search" });
    fireEvent.change(query, { target: { value: "export" } });
    fireEvent.click(await screen.findByRole("option", { name: "Export this session as Markdown" }));
    const path = `/api/v0/sessions/${SESSION_ID}/markdown`;
    expect(saved).toEqual([path, path]);
  },
);
