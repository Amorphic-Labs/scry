import { QueryClient, QueryClientProvider, QueryObserver } from "@tanstack/react-query";
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { formatClockSeconds } from "#/components/charts/format";
import type { LiveFeed } from "#/lib/live-feed";
import { ServerStatus } from "./server-status";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const NOW_MS = Date.parse("2026-04-10T10:17:00Z");

function renderStatus() {
  vi.useFakeTimers({
    toFake: ["Date", "setTimeout", "clearTimeout", "setInterval", "clearInterval"],
  });
  vi.setSystemTime(NOW_MS);
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: Infinity } },
  });
  let send = (_event: MessageEvent<string>) => {};
  let disconnect = () => {};
  const close = vi.fn();
  function openFeed(): LiveFeed {
    return {
      addEventListener(type, listener: (event: MessageEvent<string>) => void) {
        if (type === "message") send = listener;
        if (type === "error") disconnect = () => listener(new MessageEvent("error"));
      },
      close,
    };
  }
  const { unmount } = render(
    <QueryClientProvider client={client}>
      <ServerStatus openFeed={openFeed} />
    </QueryClientProvider>,
  );
  return {
    client,
    close,
    unmount,
    captureTick: () => send,
    tick: () => act(() => send(new MessageEvent("message", { data: '{"kind":"tick"}' }))),
    disconnect: () => act(disconnect),
  };
}

function advance(ms: number) {
  act(() => {
    vi.advanceTimersByTime(ms);
  });
}

test("silence dates the oldest displayed read, ignores other pages and keeps counting until a tick", () => {
  const { client, tick, close, unmount } = renderStatus();
  client.setQueryData(["previous"], 1, { updatedAt: NOW_MS - 80_000 });
  const active = (name: string, ageMs: number) =>
    new QueryObserver(client, {
      queryKey: [name],
      queryFn: () => 2,
      initialData: 1,
      initialDataUpdatedAt: NOW_MS - ageMs,
    }).subscribe(() => {});
  const stopOlder = active("older", 10_000);
  const stopNewer = active("newer", 1000);
  advance(3000);
  tick();
  advance(3000);
  expect(screen.queryByText(/stopped answering/u)).toBeNull();
  advance(2000);
  expect(
    screen.getByText(`Figures from ${formatClockSeconds(NOW_MS - 10_000)} (18 s ago).`),
  ).toBeTruthy();
  expect(close).toHaveBeenCalledOnce();
  advance(1000);
  expect(screen.getByText(/19 s ago/u)).toBeTruthy();
  act(stopOlder);
  expect(
    screen.getByText(`Figures from ${formatClockSeconds(NOW_MS - 1000)} (10 s ago).`),
  ).toBeTruthy();
  tick();
  expect(screen.queryByText(/stopped answering/u)).toBeNull();
  stopNewer();
  unmount();
  advance(5000);
  expect(close).toHaveBeenCalledTimes(2);
});

test("a feed error warns at once and never invents a time before a first answer", () => {
  const { disconnect } = renderStatus();
  disconnect();
  expect(screen.getByText("scry stopped answering.")).toBeTruthy();
  expect(screen.getByText("No figures loaded.")).toBeTruthy();
});

test("an overdue timer on wake gives the server one chance to answer", () => {
  const { close } = renderStatus();
  vi.setSystemTime(NOW_MS + 60_000);
  advance(4500);
  expect(close).toHaveBeenCalledOnce();
  expect(screen.queryByText(/stopped answering/u)).toBeNull();
  advance(4500);
  expect(screen.getByText("scry stopped answering.")).toBeTruthy();
});

test("a tick queued before the stream closed cannot hide the warning", () => {
  const status = renderStatus();
  const send = new MessageEvent("message", { data: '{"kind":"tick"}' });
  const before = status.captureTick();
  advance(5000);
  act(() => before(send));
  expect(screen.getByText("scry stopped answering.")).toBeTruthy();
  status.tick();
  expect(screen.queryByText(/stopped answering/u)).toBeNull();
});

test("hiding closes the feed and returning starts a new deadline", () => {
  const hidden = vi.spyOn(document, "hidden", "get");
  try {
    const { close } = renderStatus();
    hidden.mockReturnValue(true);
    document.dispatchEvent(new Event("visibilitychange"));
    expect(close).toHaveBeenCalledOnce();
    advance(10_000);
    expect(screen.queryByText(/stopped answering/u)).toBeNull();
    hidden.mockReturnValue(false);
    document.dispatchEvent(new Event("visibilitychange"));
    advance(4500);
    expect(screen.getByText("scry stopped answering.")).toBeTruthy();
  } finally {
    hidden.mockRestore();
  }
});

test("the existing live region announces an outage once while the age changes beside it", () => {
  const { client, disconnect, tick } = renderStatus();
  const stop = new QueryObserver(client, {
    queryKey: ["current"],
    initialData: 1,
    queryFn: () => 2,
  }).subscribe(() => {});
  const status = screen.getByRole("status");
  expect(status.textContent).toBe("");
  disconnect();
  expect(screen.getByText(`Figures from ${formatClockSeconds(NOW_MS)} (just now).`)).toBeTruthy();
  expect(status.textContent).toBe("scry stopped answering.");
  const text = status.firstChild;
  advance(2000);
  expect(screen.getByText(/2 s ago/u)).toBeTruthy();
  expect(screen.getByRole("status").firstChild).toBe(text);
  expect(status.textContent).toBe("scry stopped answering.");
  tick();
  expect(status.textContent).toBe("");
  stop();
});
