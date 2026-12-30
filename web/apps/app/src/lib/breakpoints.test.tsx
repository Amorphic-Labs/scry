import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { useIsBelow, useIsPhone } from "./breakpoints";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

function Width() {
  return <p>{useIsPhone() ? "phone" : "wider"}</p>;
}

test("the sm breakpoint's range query decides a phone, and the width follows the viewport across it", () => {
  const changes = new Set<() => void>();
  let matches = true;
  const queries: string[] = [];
  vi.stubGlobal("matchMedia", (query: string) => ({
    get matches() {
      queries.push(query);
      return matches;
    },
    addEventListener: (_type: string, listener: () => void) => changes.add(listener),
    removeEventListener: (_type: string, listener: () => void) => changes.delete(listener),
  }));
  render(<Width />);
  expect(screen.getByText("phone")).toBeDefined();

  matches = false;
  act(() => {
    for (const listener of changes) listener();
  });
  expect(screen.getByText("wider")).toBeDefined();
  expect(new Set(queries)).toEqual(new Set(["(width < 40rem)"]));
});

test("the lg breakpoint reads its own range query", () => {
  const queries: string[] = [];
  vi.stubGlobal("matchMedia", (query: string) => ({
    get matches() {
      queries.push(query);
      return query === "(width < 64rem)";
    },
    addEventListener: () => {},
    removeEventListener: () => {},
  }));
  function Narrow() {
    return <p>{useIsBelow("lg") ? "narrow" : "wide"}</p>;
  }
  render(<Narrow />);
  expect(screen.getByText("narrow")).toBeDefined();
  expect(new Set(queries)).toEqual(new Set(["(width < 64rem)"]));
});
