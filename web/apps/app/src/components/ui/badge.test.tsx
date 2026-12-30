import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { Badge } from "./badge";

afterEach(cleanup);

test("a slow tag carries its gauge beside its label, as every status tag carries an icon", () => {
  render(
    <>
      <Badge variant="slow">slow</Badge>
      <Badge>cached</Badge>
    </>,
  );

  expect(screen.getByText("slow").querySelector("svg[aria-hidden=true]")).not.toBeNull();
  expect(screen.getByText("cached").querySelector("svg")).toBeNull();
});
