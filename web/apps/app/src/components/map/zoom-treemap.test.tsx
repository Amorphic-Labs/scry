import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { ZoomTreemap } from "./zoom-treemap";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

test("a cut group name and the full name both work for voice commands", () => {
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(
    new DOMRect(0, 0, 120, 80),
  );
  const label = "A repository with a long name";
  render(
    <ZoomTreemap
      root={{
        id: "all",
        label: "All",
        value: 0,
        children: [
          { id: "group", label, value: 0, children: [{ id: "child", label: "Child", value: 10 }] },
          { id: "other", label: "Other", value: 1 },
        ],
      }}
      path={[]}
      onZoom={() => undefined}
      selectedId={null}
      onSelect={() => undefined}
      format={String}
      measure="calls"
      height={80}
      nav={null}
      empty={null}
    />,
  );
  const fragment = screen.getByText(/…$/u);
  expect(fragment.closest("button")?.getAttribute("aria-label")).toContain(
    `${fragment.textContent}, ${label}`,
  );
  expect(
    screen.getByRole("button", {
      name: `${fragment.textContent}, ${label}, 10 calls, 90.9% of All`,
    }),
  ).toBe(fragment.closest("button"));
});

test("refreshing a highlighted tile updates its value and share in both readouts", () => {
  // Leave the tile too small for its name so the pointer card also shows.
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(
    new DOMRect(0, 0, 120, 80),
  );
  const map = (value: number) => (
    <ZoomTreemap
      root={{
        id: "all",
        label: "All",
        value: 0,
        children: [
          { id: "a", label: "Model with a long name", value },
          { id: "b", label: "Second", value: 100 },
        ],
      }}
      path={[]}
      selectedId={null}
      onSelect={() => undefined}
      onZoom={() => undefined}
      format={String}
      measure="calls"
      height={80}
      nav={null}
      empty={null}
    />
  );
  const { rerender } = render(map(80));
  const tile = screen.getByRole("button", { name: /^Model with a long name/u });
  act(() => tile.focus());
  fireEvent.pointerEnter(tile);
  expect(screen.getAllByText("80 calls · 44%")).toHaveLength(2);
  rerender(map(100));
  expect(screen.getAllByText("100 calls · 50%")).toHaveLength(2);
  rerender(map(0));
  expect(screen.getByText("100 calls")).toBeDefined();
  expect(screen.queryByText("Model with a long name")).toBeNull();
});
