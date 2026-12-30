import { cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { TimeRuler } from "./time-ruler";

afterEach(cleanup);

test("a brush the browser cancels, as it does a touch drag it takes for scrolling, is dropped", () => {
  const { container } = render(
    <TimeRuler span={{ startMs: 0, durationMs: 600_000 }} onBrush={vi.fn()} />,
  );
  const track = container.querySelector<HTMLElement>("[data-time-track]");
  if (track === null) throw new Error("the ruler has no track");
  track.setPointerCapture = vi.fn();
  track.getBoundingClientRect = () => new DOMRect(0, 0, 600, 32);
  const selection = () => container.querySelector("[class*='ring-cursor']");

  fireEvent.pointerDown(track, { button: 0, clientX: 100 });
  fireEvent.pointerMove(track, { clientX: 300 });
  expect(selection()).not.toBeNull();

  fireEvent.pointerCancel(track);
  expect(selection()).toBeNull();
});
