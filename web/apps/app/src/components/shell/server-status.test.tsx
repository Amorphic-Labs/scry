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
