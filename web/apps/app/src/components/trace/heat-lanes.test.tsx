import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { HeatLanes } from "./heat-lanes";

afterEach(cleanup);

test("a lane's link stays reachable inside the lanes' named group, under no image role", () => {
  render(
    <HeatLanes
      summary="Failed tool calls over time: Bash peaks at 4"
      lanes={[
        {
          id: "bash",
          label: <a href="/tools/bash">Bash</a>,
          cells: [{ startMs: 0, endMs: 60_000, share: 1, text: "4 failures" }],
        },
      ]}
      span={{ startMs: 0, durationMs: 600_000 }}
      legend={null}
    />,
  );

  const lanes = screen.getByRole("group", { name: "Failed tool calls over time: Bash peaks at 4" });
  const link = screen.getByRole("link", { name: "Bash" });
  expect(lanes.contains(link)).toBe(true);
  // An image role makes its children presentational, so a screen reader would never reach the link.
  expect(link.closest('[role="img"]')).toBeNull();
});
