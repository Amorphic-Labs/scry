import { getListAlertsMockHandler } from "@scry/api/endpoints/monitors/monitors.msw";
import type { AlertListOutput } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { LookDot } from "./look-dot";

type Alert = AlertListOutput["alerts"][number];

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

/** The alert of the monitor `name`, firing or pending. */
function alert(name: string, category: Alert["category"], kind: "firing" | "pending"): Alert {
  const opened = {
    alert_id: "00000000-0000-4000-8000-0000000000a1",
    severity: "critical",
    target: { kind: "no_data" },
    unit: "count",
    value: 1,
  } as const;
  return {
    monitor_id: "00000000-0000-4000-8000-00000000001a",
    name,
    category,
    subject: "monitor:00000000-0000-4000-8000-00000000001a",
    fingerprint: null,
    state:
      kind === "firing"
        ? { ...opened, kind, fired_at: "2026-01-01T00:20:00Z" }
        : { ...opened, kind, pending_since: "2026-01-01T00:20:00Z" },
  };
}

/** Renders the dot over `alerts`, returning its query client, whose cache shows the read land. */
function renderDot(alerts: Alert[]): QueryClient {
  server.use(getListAlertsMockHandler({ alerts }));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <LookDot />
    </QueryClientProvider>,
  );
  return queryClient;
}

test("the dot names each monitor of lost records or a full resource that fires, once", async () => {
  renderDot([
    alert("Pipeline loop failing", "data_loss", "firing"),
    alert("Pipeline loop failing", "data_loss", "firing"),
    alert("Data disk low", "resource", "firing"),
    alert("Tool failing", "behaviour", "firing"),
  ]);
  expect(
    await screen.findByText("Needs a look: Pipeline loop failing, Data disk low"),
  ).toBeTruthy();
});

test("the dot stays off for agents' behaviour and for alerts that haven't fired", async () => {
  const queryClient = renderDot([
    alert("Tool failing", "behaviour", "firing"),
    alert("Unmapped records", "data_loss", "pending"),
  ]);
  // Nothing showing proves nothing until the read has landed.
  await waitFor(() => {
    expect(queryClient.getQueryCache().getAll()[0]?.state.status).toBe("success");
  });
  expect(screen.queryByText(/Needs a look/u)).toBeNull();
});
