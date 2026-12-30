import { getTimelineMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import { QueryClient, QueryClientProvider, noop, useInfiniteQuery } from "@tanstack/react-query";
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { setAppearance } from "#/lib/appearance";
import { BASH, step } from "./session-fixtures";
import { timelineOptions } from "./session-queries";
import { SessionTail } from "./session-tail";
import { renderInRouter } from "#/test-router";

const SESSION_ID = "00000000000000000000000000000001";
const NOW_MS = Date.UTC(2026, 10, 1, 1, 1);
const server = setupServer();
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.restoreAllMocks();
});
afterAll(() => server.close());

function Tail({ onOpenStep = noop }: { onOpenStep?: (id: string) => void }) {
  const timeline = useInfiniteQuery(timelineOptions(SESSION_ID));
  return (
    <>
      <input aria-label="Notes" />
      <SessionTail
        timeline={timeline}
        context={{ turnNumbers: new Map(), prompts: new Map(), toolArguments: new Map() }}
        runningUntilMs={NOW_MS}
        endedAt={null}
        lastActiveAt={null}
        readAtMs={NOW_MS}
        onOpenStep={onOpenStep}
      />
    </>
  );
}

test("Space pauses and resumes a running tail from page focus while editable focus keeps typing", async () => {
  server.use(getTimelineMockHandler({ items: [step("tool", BASH)], next_page_token: null }));
  await renderInRouter(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <Tail />
    </QueryClientProvider>,
    "/",
  );
  await screen.findByRole("button", { name: "Pause" });
  await screen.findByText(/1 step between/u);
  // One step spans no time, so the activity strip names no bucket length.
  expect(screen.queryByText(/buckets of/u)).toBeNull();
  const notes = screen.getByRole("textbox", { name: "Notes" });
  notes.focus();
  fireEvent.keyDown(notes, { key: " ", code: "Space" });
  expect(screen.getByRole("button", { name: "Pause" })).toBeDefined();
  notes.blur();
  fireEvent.keyDown(document.body, { key: " ", code: "Space" });
  expect(await screen.findByRole("button", { name: "Resume" })).toBeDefined();
  expect(screen.getByText(/paused, 0 newer events held back/u)).toBeDefined();
  fireEvent.keyUp(document.body, { key: " ", code: "Space" });
  fireEvent.keyDown(document.body, { key: " ", code: "Space" });
  expect(await screen.findByRole("button", { name: "Pause" })).toBeDefined();
});

test("with single-key shortcuts off, Space leaves the tail running and the button names no key", async () => {
  setAppearance({ hasSingleKeyShortcuts: false });
  try {
    server.use(getTimelineMockHandler({ items: [step("tool", BASH)], next_page_token: null }));
    await renderInRouter(
      <QueryClientProvider
        client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
      >
        <Tail />
      </QueryClientProvider>,
      "/",
    );
    const pause = await screen.findByRole("button", { name: "Pause" });
    await screen.findByText(/1 step between/u);
    fireEvent.keyDown(document.body, { key: " ", code: "Space" });
    expect(screen.getByRole("button", { name: "Pause" })).toBe(pause);
    expect(pause.getAttribute("aria-keyshortcuts")).toBeNull();
  } finally {
    setAppearance({ hasSingleKeyShortcuts: true });
  }
});

test("the events pane virtualizes its own viewport and Jump to live returns to the exact last step", async () => {
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(96);
  vi.spyOn(HTMLElement.prototype, "scrollHeight", "get").mockReturnValue(2800);
  vi.spyOn(HTMLElement.prototype, "scrollTo").mockImplementation(function (
    this: HTMLElement,
    options: ScrollToOptions | number | undefined,
  ) {
    if (typeof options !== "object") return;
    this.scrollTop = options.top ?? 0;
    this.dispatchEvent(new Event("scroll"));
  });
  server.use(
    getTimelineMockHandler({
      items: Array.from({ length: 100 }, (_, index) =>
        step(
          `tool-${String(index)}`,
          { ...BASH, name: `Command ${String(index)}` },
          { startSecond: index },
        ),
      ),
      next_page_token: null,
    }),
  );
  const openStep = vi.fn();
  await renderInRouter(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <Tail onOpenStep={openStep} />
    </QueryClientProvider>,
    "/",
  );
  const pane = await screen.findByRole("region", { name: "Live tail events" });
  const last = await within(pane).findByRole("button", { name: /Command 99/u });
  // The activity strip cuts the 99 s from the first step's start to the last's into 60 buckets.
  expect(screen.getByText("60 buckets of 1.7 s")).toBeDefined();
  expect(within(pane).queryByRole("button", { name: /Command 0\b/u })).toBeNull();
  expect(pane.scrollTop).toBe(2704);
  // A mounted row still tells a screen reader where it sits in the whole list.
  const item = last.closest("li");
  expect([item?.getAttribute("aria-posinset"), item?.getAttribute("aria-setsize")]).toEqual([
    "100",
    "100",
  ]);

  pane.scrollTop = 0;
  fireEvent.scroll(pane);
  await within(pane).findByRole("button", { name: /Command 0\b/u });
  expect(within(pane).queryByRole("button", { name: /Command 99/u })).toBeNull();
  fireEvent.click(await screen.findByRole("button", { name: "Jump to live" }));
  await waitFor(() => expect(pane.scrollTop).toBe(2704));
  fireEvent.click(await within(pane).findByRole("button", { name: /Command 99/u }));
  expect(openStep).toHaveBeenCalledWith("tool-99");
});
