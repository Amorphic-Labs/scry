import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { Panel } from "./panel";
import type { PanelState } from "./panel";

afterEach(cleanup);

function renderPanel(state: PanelState) {
  return render(
    <Panel title="Spend by model" state={state} body="padded">
      <p>Opus spent $12.40</p>
    </Panel>,
  );
}

test("a loaded panel shows its title and data", () => {
  renderPanel({ status: "success" });

  expect(screen.getByRole("heading", { name: "Spend by model" })).toBeTruthy();
  expect(screen.getByText("Opus spent $12.40")).toBeTruthy();
});

test("a loading panel announces loading in place of its data", () => {
  renderPanel({ status: "pending" });

  expect(screen.getByRole("status").textContent).toBe("Loading Spend by model");
  expect(screen.queryByText("Opus spent $12.40")).toBeNull();
});

test("an empty panel names the gap in place of its data", () => {
  renderPanel({ status: "empty", message: "No Codex data in this range" });

  expect(screen.getByText("No Codex data in this range")).toBeTruthy();
  expect(screen.queryByText("Opus spent $12.40")).toBeNull();
});

test("a failed panel with no data shows the error and retries on request", () => {
  const onRetry = vi.fn<() => void>();
  renderPanel({ status: "error", message: "The API returned 503", lastGoodTime: null, onRetry });

  expect(screen.getByRole("alert").textContent).toContain("The API returned 503");
  expect(screen.queryByText("Opus spent $12.40")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(onRetry).toHaveBeenCalledOnce();
});

test("a failed refresh with earlier data keeps it and warns by the title, with a Retry", () => {
  const onRetry = vi.fn<() => void>();
  renderPanel({
    status: "error",
    message: "The API returned 503",
    lastGoodTime: "22:30 UTC",
    onRetry,
  });

  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByText("Opus spent $12.40")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: /^Couldn't refresh: .*from 22:30 UTC\.$/ }));
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(onRetry).toHaveBeenCalledOnce();
});

test("a stale panel keeps its data and says when it was fetched, leaving the error to the page", () => {
  render(
    <Panel
      title="Spend by model"
      sub="last 7 days"
      state={{ status: "stale", lastGoodTime: "12:04" }}
      body="padded"
    >
      <p>Opus spent $12.40</p>
    </Panel>,
  );

  expect(screen.getByText("Opus spent $12.40")).toBeTruthy();
  expect(screen.getByText(/last 7 days/u).textContent).toBe("last 7 days · as of 12:04");
  expect(screen.queryByRole("alert")).toBeNull();
});

test("a context line follows the title in the header, before the actions", () => {
  render(
    <Panel
      title="Needs a look"
      context="1,234,567 records in the last 7 days"
      actions={<button type="button">Refresh</button>}
      state={{ status: "success" }}
      body="flush"
    >
      <p>Rows</p>
    </Panel>,
  );

  const header = screen.getByRole("heading", { name: "Needs a look" }).parentElement;
  expect(header?.textContent).toBe("Needs a look1,234,567 records in the last 7 daysRefresh");
});
