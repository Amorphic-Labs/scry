import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { Table, TableBody, TableCell, TableRow } from "./table";
import { TruncatedPath } from "./truncated-path";

afterEach(cleanup);

test("a path keeps its last segment whole, so only its middle can be cut", () => {
  render(<TruncatedPath path="platform/services/ingest/otel-bridge" />);

  const tail = screen.getByText("/otel-bridge");
  expect(tail.className).toContain("shrink-0");
  expect(screen.getByText("platform/services/ingest").className).toContain("truncate");
});

test("hovering a path shows the whole path", async () => {
  render(<TruncatedPath path="platform/services/ingest/otel-bridge" />);

  const trigger = screen.getByText("/otel-bridge").parentElement ?? document.body;
  fireEvent.pointerEnter(trigger, { pointerType: "mouse" });
  fireEvent.mouseEnter(trigger);
  fireEvent.mouseMove(trigger);
  expect(await screen.findByText("platform/services/ingest/otel-bridge")).toBeDefined();
});

test("a name without a slash is one run that ends in an ellipsis", () => {
  const { container } = render(<TruncatedPath path="scry" />);
  expect(container.querySelectorAll("span span")).toHaveLength(1);
});

test("a cut head ends on a whole character, so its ellipsis meets the last segment", () => {
  render(<TruncatedPath path="platform/services/ingest/otel-bridge" />);

  expect(screen.getByText("platform/services/ingest").className).toContain("round(down,");
  expect(
    screen.getByText("/otel-bridge").parentElement?.style.getPropertyValue("--tail-length"),
  ).toBe("12");
});

test("a short path's box takes the path's own width, so it isn't cut in a row of facts", () => {
  render(<TruncatedPath path="main" />);

  const box = screen.getByText("main").parentElement;
  expect(box?.className).toContain("w-max");
  expect(box?.className).toContain("max-w-full");
  // A pixel's slack, since layout can put the path's width under its characters' sum.
  expect(screen.getByText("main").className).toContain("*var(--char)+1px,var(--char))");
});

test("a path in wider glyphs than the font's gives way where its box ends, not on a character", () => {
  render(<TruncatedPath path="/home/工作/project" />);

  expect(screen.getByText("/home/工作").className).not.toContain("round(down,");
  expect(screen.getByText("/home/工作").className).toContain("truncate");
});

test("hovering a path shows its tip in place of the path", async () => {
  render(<TruncatedPath path="main" tip="main at 1a2b3c4d5e" />);

  const trigger = screen.getByText("main").parentElement ?? document.body;
  fireEvent.pointerEnter(trigger, { pointerType: "mouse" });
  fireEvent.mouseEnter(trigger);
  fireEvent.mouseMove(trigger);
  expect(await screen.findByText("main at 1a2b3c4d5e")).toBeDefined();
});

test("a focused row shows the whole path, until Escape closes it", async () => {
  render(
    <Table>
      <TableBody>
        <TableRow>
          <TableCell>
            <a href="#ses_1">ses_1</a>
          </TableCell>
          <TableCell>
            <TruncatedPath path="platform/services/ingest/otel-bridge" />
          </TableCell>
        </TableRow>
      </TableBody>
    </Table>,
  );
  expect(screen.queryByText("platform/services/ingest/otel-bridge")).toBeNull();

  act(() => {
    screen.getByRole("link", { name: "ses_1" }).focus();
  });
  expect(await screen.findByText("platform/services/ingest/otel-bridge")).toBeDefined();

  fireEvent.keyDown(document.body, { key: "Escape" });
  await waitFor(() => {
    expect(screen.queryByText("platform/services/ingest/otel-bridge")).toBeNull();
  });
});
