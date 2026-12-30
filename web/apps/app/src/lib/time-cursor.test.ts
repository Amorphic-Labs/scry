import { expect, test, vi } from "vite-plus/test";
import {
  anchorKeyboardCard,
  clearTimeCursor,
  onTimeCursor,
  onTimeCursorReset,
  resetTimeCursor,
  setTimeCursor,
} from "./time-cursor";

test("Escape clears a mark drawn before the cursor's first frame", () => {
  const draw = vi.fn();
  const stop = onTimeCursor(draw);
  try {
    setTimeCursor(1000, "chart");
    expect(draw).not.toHaveBeenCalled();
    globalThis.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    expect(draw).toHaveBeenCalledWith(null);
  } finally {
    stop();
    resetTimeCursor();
  }
});

test("a chart losing focus clears only its own cursor and leaves the next card open", () => {
  const draw = vi.fn();
  const close = vi.fn();
  const stop = onTimeCursor(draw);
  const remove = onTimeCursorReset(close);
  try {
    setTimeCursor(1000, "chart");
    clearTimeCursor({ source: "chart" });
    expect(draw).toHaveBeenCalledWith(null);
    setTimeCursor(2000, "track");
    clearTimeCursor({ source: "chart" });
    expect(draw).toHaveBeenCalledTimes(1);
    expect(close).not.toHaveBeenCalled();
  } finally {
    stop();
    remove();
    resetTimeCursor();
  }
});

test("a late scroll from focusing the chart leaves the first keyboard readout in place", () => {
  const close = vi.fn();
  const remove = onTimeCursorReset(close);
  try {
    anchorKeyboardCard();
    document.dispatchEvent(new Event("scroll"));
    expect(close).not.toHaveBeenCalled();
    vi.stubGlobal("scrollY", globalThis.scrollY + 20);
    document.dispatchEvent(new Event("scroll"));
    expect(close).toHaveBeenCalledTimes(1);
  } finally {
    vi.unstubAllGlobals();
    remove();
    resetTimeCursor();
  }
});

test("a scroll without a time cursor dismisses other cards without redrawing timelines", () => {
  const draw = vi.fn();
  const close = vi.fn();
  const stop = onTimeCursor(draw);
  const remove = onTimeCursorReset(close);
  try {
    globalThis.dispatchEvent(new Event("scroll"));
    expect(close).toHaveBeenCalledTimes(1);
    expect(draw).not.toHaveBeenCalled();
  } finally {
    stop();
    remove();
  }
});
