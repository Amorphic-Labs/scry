import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { RoutePending } from "./route-pending";

afterEach(cleanup);

test("the pending page announces that the page is loading", () => {
  render(<RoutePending />);

  expect(screen.getByRole("status").textContent).toBe("Loading…");
});
