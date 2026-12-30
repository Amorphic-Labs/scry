import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { CodeBlock } from "./code-block";

afterEach(cleanup);

test("a code block is a named stop in the tab order, so a keyboard can scroll its long lines", () => {
  render(<CodeBlock code={`$ scry ingest --source ${"otel-bridge/".repeat(20)}`} />);

  expect(screen.getByRole("region", { name: "Code" }).tabIndex).toBe(0);
});
