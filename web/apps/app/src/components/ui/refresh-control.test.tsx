import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { RefreshControl } from "./refresh-control";

afterEach(cleanup);

const noop = () => undefined;

/** The freshness line's visible text, without the menu's spoken interval. */
function freshness(): string | null | undefined {
  return document.querySelector("[data-slot=freshness]")?.textContent;
}

test("after a failed refresh the line warns that the data is stale, with its time", () => {
  const twelveOhFour = new Date(2026, 10, 3, 12, 4).getTime();
  render(
    <RefreshControl
      updatedAtMs={twelveOhFour}
      staleSinceMs={twelveOhFour}
      intervalMs={30_000}
      onIntervalChange={noop}
      onRefresh={noop}
    />,
  );

  expect(freshness()).toBe("Stale, 12:04");
});

test("the age reads in whole seconds", () => {
  render(
    <RefreshControl
      updatedAtMs={Date.now()}
      staleSinceMs={null}
      intervalMs={30_000}
      onIntervalChange={noop}
      onRefresh={noop}
    />,
  );

  const age = screen.getByText(/ago$/u);
  expect(age.textContent).toMatch(/^\d+ s ago$/u);
});

test("the line opens the interval menu and names the interval; the button beside it refreshes", () => {
  const refreshes: string[] = [];
  render(
    <RefreshControl
      updatedAtMs={Date.now()}
      staleSinceMs={null}
      intervalMs={30_000}
      onIntervalChange={noop}
      onRefresh={() => refreshes.push("now")}
    />,
  );

  const line = screen.getByRole("button", { name: /auto-refresh every 30 seconds$/u });
  expect(line.textContent).toMatch(/^Live, /u);
  fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
  expect(refreshes).toEqual(["now"]);
});
