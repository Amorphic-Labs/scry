import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRouter,
} from "@tanstack/react-router";
import { render } from "@testing-library/react";
import type { RenderResult } from "@testing-library/react";
import type { ReactNode } from "react";
import { spendBasisSearchSchema } from "#/lib/billing";

/**
 * Renders `ui` as the only route of a memory router opened at `url`, such as "/?basis=spent", so a
 * component that reads the root route's search, such as the cost basis, renders as it does in
 * the app. The router has loaded before the render, so the first render shows `ui`.
 */
export async function renderInRouter(ui: ReactNode, url: string): Promise<RenderResult> {
  const router = createRouter({
    routeTree: createRootRoute({ validateSearch: spendBasisSearchSchema, component: () => ui }),
    history: createMemoryHistory({ initialEntries: [url] }),
  });
  await router.load();
  return render(<RouterProvider router={router} />);
}
