import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { useHasShown } from "./has-shown";

/** The observers the hook made, newest last, so a test can report what scrolled on screen. */
const observers: FakeObserver[] = [];

// happy-dom's IntersectionObserver never reports, so the test reports for it. A class, since the
// hook constructs the observer with `new`.
class FakeObserver {
  readonly callback: IntersectionObserverCallback;
  isConnected = true;
  constructor(callback: IntersectionObserverCallback) {
    this.callback = callback;
    observers.push(this);
  }
  observe(): void {}
  disconnect(): void {
    this.isConnected = false;
  }
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  observers.length = 0;
});

function Watched() {
  const [ref, hasShown] = useHasShown();
  return <section ref={ref}>{hasShown ? "shown" : "below the fold"}</section>;
}

/** Reports to the newest observer whether its element is on screen. */
function report(isIntersecting: boolean): void {
  const observer = observers.at(-1);
  if (observer === undefined) throw new Error("cannot report without an observer");
  const entry: Pick<IntersectionObserverEntry, "isIntersecting"> = { isIntersecting };
  act(() => {
    observer.callback(
      // oxlint-disable-next-line typescript/no-unsafe-type-assertion -- the hook reads only isIntersecting
      [entry as IntersectionObserverEntry],
      // oxlint-disable-next-line typescript/no-unsafe-type-assertion -- the hook ignores the observer argument
      observer as unknown as IntersectionObserver,
    );
  });
}

test("an element counts as shown once any of it is on screen, and stays so", () => {
  vi.stubGlobal("IntersectionObserver", FakeObserver);
  render(<Watched />);
  expect(screen.getByText("below the fold")).toBeDefined();

  report(false);
  expect(screen.getByText("below the fold")).toBeDefined();

  report(true);
  expect(screen.getByText("shown")).toBeDefined();
  // Once shown, nothing watches it any more, so scrolling away keeps its reads.
  expect(observers.every((observer) => !observer.isConnected)).toBe(true);
});
