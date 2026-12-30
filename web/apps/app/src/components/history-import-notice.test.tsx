import { getHistoryImportQueryKey } from "@scry/api/endpoints/pipeline/pipeline";
import { getHistoryImportMockHandler } from "@scry/api/endpoints/pipeline/pipeline.msw";
import type { HistoryImport } from "@scry/api/model";
import { QueryClient, QueryClientProvider, useQuery } from "@tanstack/react-query";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { HistoryImportNotice } from "./history-import-notice";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.useRealTimers();
});
afterAll(() => {
  server.close();
});

const DONE: HistoryImport = {
  is_importing: false,
  is_waiting_for_disk: false,
  sessions_ready: 5000,
  sessions_total: 5000,
};

/** Renders the notice beside a figure, the query `["figure"]`, and returns their cache. */
function renderNotice(): QueryClient {
  const queryClient = new QueryClient();
  function Figure() {
    useQuery({ queryKey: ["figure"], queryFn: () => 1, staleTime: Infinity });
    return null;
  }
  render(
    <QueryClientProvider client={queryClient}>
      <HistoryImportNotice />
      <Figure />
    </QueryClientProvider>,
  );
  return queryClient;
}

/** Waits for the progress's first answer, which shows nothing itself while nothing is imported. */
async function firstAnswer(queryClient: QueryClient): Promise<void> {
  await act(() =>
    vi.waitFor(() =>
      expect(queryClient.getQueryState(getHistoryImportQueryKey())?.status).toBe("success"),
    ),
  );
}

test("an import shows its progress, announces itself once, and reads the figures again as it ends", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  const answers: HistoryImport[] = [
    { is_importing: true, is_waiting_for_disk: false, sessions_ready: 1240, sessions_total: 5000 },
    { is_importing: true, is_waiting_for_disk: false, sessions_ready: 1890, sessions_total: 5120 },
  ];
  server.use(getHistoryImportMockHandler(() => answers.shift() ?? DONE));
  const queryClient = renderNotice();
  const figureReads = () => queryClient.getQueryState(["figure"])?.dataUpdateCount;

  await screen.findByText("1,240 of 5,000 sessions found so far are ready.");
  const announced = screen.getByRole("status");
  expect(announced.textContent).toBe(
    "Importing your history. Totals are incomplete until it finishes.",
  );

  const changes: MutationRecord[] = [];
  const observer = new MutationObserver((records) => changes.push(...records));
  observer.observe(announced, { childList: true, characterData: true, subtree: true });
  act(() => {
    vi.advanceTimersByTime(30_000);
  });
  await screen.findByText("1,890 of 5,120 sessions found so far are ready.");
  expect(changes).toEqual([]);
  observer.disconnect();
  expect(figureReads()).toBe(1);

  act(() => {
    vi.advanceTimersByTime(30_000);
  });
  // waitFor polls on the interval faked above.
  vi.useRealTimers();
  await waitFor(() => expect(figureReads()).toBe(2));
  expect(screen.queryByRole("note")).toBeNull();
});

test("a page opened before any session is found shows the import at its next poll", async () => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  const answers: HistoryImport[] = [
    { is_importing: false, is_waiting_for_disk: false, sessions_ready: 0, sessions_total: 0 },
    { is_importing: true, is_waiting_for_disk: false, sessions_ready: 0, sessions_total: 40 },
  ];
  server.use(getHistoryImportMockHandler(() => answers.shift() ?? DONE));
  await firstAnswer(renderNotice());
  // Mounted before its text, or a screen reader wouldn't announce it.
  const announced = screen.getByRole("status");

  act(() => {
    vi.advanceTimersByTime(30_000);
  });
  await screen.findByText("0 of 40 sessions found so far are ready.");
  expect(screen.getByRole("status")).toBe(announced);
  expect(announced.textContent).toContain("Importing your history.");
});

test("an install with its history in shows no notice", async () => {
  server.use(getHistoryImportMockHandler(DONE));
  await firstAnswer(renderNotice());
  expect(screen.getByRole("status").textContent).toBe("");
  expect(screen.queryByRole("note")).toBeNull();
});

test("an import that waits for the disk says so, even before it finds a session", async () => {
  server.use(
    getHistoryImportMockHandler({
      is_importing: false,
      is_waiting_for_disk: true,
      sessions_ready: 0,
      sessions_total: 0,
    }),
  );
  renderNotice();
  await screen.findByRole("note");
  expect(screen.getByRole("status").textContent).toMatch(/^The import of your history is paused/u);
});
