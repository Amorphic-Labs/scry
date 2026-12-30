import { getListSessionsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import { listItem } from "#/routes/sessions/-components/session-fixtures";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { destinations } from "#/lib/shortcuts";
import { RECENT_PAGES_KEY } from "#/lib/recent-pages";
import { shellHandlers } from "#/test-shell";
import { CommandPalette } from "./command-palette";

const server = setupServer(...shellHandlers);
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  localStorage.clear();
  server.resetHandlers();
});
afterAll(() => server.close());

const PAGES = destinations([{ id: "quota", nav: [{ label: "Quota", to: "/latency" }] }]);

function optionNames() {
  return screen.getAllByRole("option").map((option) => option.textContent);
}

async function renderPalette() {
  const onClose = vi.fn<() => void>();
  const onNavigate = vi.fn<(to: string) => void>();
  const exportCsv = vi.fn<() => void>();
  const router = createRouter({
    routeTree: createRootRoute({
      component: () => (
        <CommandPalette
          onClose={onClose}
          destinations={PAGES}
          actions={[{ label: "Export CSV", run: exportCsv }]}
          onNavigate={onNavigate}
        />
      ),
    }),
    history: createMemoryHistory(),
  });
  render(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await screen.findByRole("combobox", { name: "Search" });
  return { onClose, onNavigate, exportCsv };
}

function search(query: string) {
  fireEvent.change(screen.getByRole("combobox", { name: "Search" }), {
    target: { value: query },
  });
}

test("a failed session search can retry without losing the query or matching pages", async () => {
  server.use(
    http.get("*/api/v0/sessions", () => HttpResponse.error(), { once: true }),
    getListSessionsMockHandler({
      items: [listItem({ title: "Check quota limits" })],
      next_page_token: null,
      session_count: 1,
      facets: { harness: [], status: [], model: [], cwd: [], project: [] },
      as_of: "2026-11-01T02:00:00Z",
    }),
  );
  await renderPalette();
  search("quota");
  const retry = await screen.findByRole("button", { name: "Retry" });
  expect(optionNames()).toContain("QuotaGQ");
  fireEvent.click(retry);
  await screen.findByRole("option", { name: /Check quota limits/u });
  expect(screen.queryByText("Couldn’t load sessions")).toBeNull();
  expect(screen.getByRole("combobox", { name: "Search" })).toHaveProperty("value", "quota");
  expect(optionNames()).toEqual(["QuotaGQ", "Check quota limits"]);
});

test("an empty query lists every page and no actions", async () => {
  await renderPalette();

  const options = screen.getAllByRole("option").map((option) => option.textContent);
  expect(options).toEqual(["HomeGH", "QuotaGQ", "SettingsGS"]);
});

test("a query lists the matching feature actions", async () => {
  await renderPalette();

  search("export");

  screen.getByRole("option", { name: "Export CSV" });
  expect(screen.queryByRole("option", { name: /Quota/ })).toBeNull();
});

test("a query nothing matches says so", async () => {
  await renderPalette();

  search("zzz");

  screen.getByText("No pages or actions match “zzz”");
});

test("running an action closes the palette", async () => {
  const { onClose, exportCsv } = await renderPalette();

  search("export");
  fireEvent.click(screen.getByRole("option", { name: "Export CSV" }));

  expect(onClose).toHaveBeenCalledOnce();
  expect(exportCsv).toHaveBeenCalledOnce();
});

test("choosing a page closes the palette and goes there", async () => {
  const { onClose, onNavigate } = await renderPalette();

  fireEvent.click(screen.getByRole("option", { name: /Quota/ }));

  expect(onClose).toHaveBeenCalledOnce();
  expect(onNavigate).toHaveBeenCalledWith("/latency");
});

test("an empty query lists the recent pages it knows first, newest first", async () => {
  localStorage.setItem(
    RECENT_PAGES_KEY,
    JSON.stringify(["/settings", "/sessions/ses_1", "/latency", "/"]),
  );

  await renderPalette();

  // A session page is no destination of the palette, so it isn't listed.
  expect(optionNames()).toEqual(["Settings", "Quota", "Home", "HomeGH", "QuotaGQ", "SettingsGS"]);
  search("quo");
  expect(optionNames()).toEqual(["QuotaGQ"]);
});

test("unreadable stored recent pages show no recent group", async () => {
  localStorage.setItem(RECENT_PAGES_KEY, "{not json");

  await renderPalette();

  expect(optionNames()).toEqual(["HomeGH", "QuotaGQ", "SettingsGS"]);
});
