import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { HarnessBadge } from "./harness-badge";

afterEach(cleanup);

test("a harness reads as its name, its logo hidden from screen readers", () => {
  render(<HarnessBadge harness="claude-code" />);

  const badge = screen.getByText("Claude Code");
  expect(badge.textContent).toBe("Claude Code");
  expect(badge.querySelector("svg")?.getAttribute("aria-hidden")).toBe("true");
});
