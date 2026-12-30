import { NetworkError } from "@scry/api/fetch";
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { RouteError } from "./route-error";

afterEach(cleanup);

test.each([
  { thrown: new Error("The card failed to render."), message: "Something went wrong." },
  { thrown: new NetworkError("Failed to fetch"), message: "Can't reach scry." },
])("the error page shows $message and retries on request", async ({ thrown, message }) => {
  const reset = vi.fn<() => void>();
  const router = createRouter({
    routeTree: createRootRoute({ component: () => <RouteError error={thrown} reset={reset} /> }),
    history: createMemoryHistory(),
  });
  render(<RouterProvider router={router} />);

  expect((await screen.findByRole("alert")).textContent).toContain(message);
  screen.getByRole("heading", { name: "This page couldn't load", level: 2 });
  expect(screen.getByText("Go to Home").closest("a")?.getAttribute("href")).toBe("/");
  fireEvent.click(screen.getByRole("button", { name: "Try again" }));
  expect(reset).toHaveBeenCalledOnce();
});
