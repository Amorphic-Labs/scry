import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { FlowSankey } from "./flow-sankey";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

test("each node's button stays reachable inside the flows' named group, under no image role", () => {
  // happy-dom lays nothing out, so the box measures as a desktop panel's width.
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(
    new DOMRect(0, 0, 800, 240),
  );
  render(
    <FlowSankey
      nodes={[
        { id: "claude-code", label: "Claude Code", color: "red" },
        { id: "opus", label: "Opus", color: "blue" },
      ]}
      links={[{ source: "claude-code", target: "opus", value: 1200 }]}
      format={String}
      measure="tokens"
      height={240}
      focusId={null}
      onFocus={() => undefined}
    />,
  );

  const flows = screen.getByRole("group", { name: "Flows of tokens" });
  const node = screen.getByRole("button", { name: "Opus, 1200 tokens" });
  expect(flows.contains(node)).toBe(true);
  // An image role makes its children presentational, so a screen reader would never reach a node.
  expect(node.closest('[role="img"]')).toBeNull();
});
