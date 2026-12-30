import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { DevDataMenu } from "./dev-data-menu";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.clear();
});

function renderMenu() {
  const router = createRouter({
    routeTree: createRootRoute({ component: DevDataMenu }),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
}

test("the dev menu names the network mode this browser keeps", async () => {
  localStorage.setItem("scry.dev-network", JSON.stringify("slow"));
  renderMenu();

  expect((await screen.findByRole("button")).textContent).toBe("Typical week · Slow");
});

test("the dev menu opens on the normal network when the browser blocks storage", async () => {
  vi.stubGlobal("localStorage", {
    getItem: () => {
      throw new DOMException("storage is blocked", "SecurityError");
    },
  });
  renderMenu();

  expect((await screen.findByRole("button")).textContent).toBe("Typical week");
});
