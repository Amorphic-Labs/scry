import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { TruncatedText } from "./truncated-text";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

test("a long press on a touch screen opens the tip and a short tap does not", () => {
  vi.useFakeTimers();
  render(<TruncatedText tip="claude-sonnet-5-5-20260101">sonnet</TruncatedText>);
  const text = screen.getByText("sonnet");

  fireEvent.pointerDown(text, { pointerType: "touch" });
  act(() => void vi.advanceTimersByTime(100));
  fireEvent.pointerUp(text, { pointerType: "touch" });
  fireEvent.pointerLeave(text, { pointerType: "touch" });
  act(() => void vi.advanceTimersByTime(1000));
  expect(screen.queryByText("claude-sonnet-5-5-20260101")).toBeNull();

  fireEvent.pointerDown(text, { pointerType: "touch" });
  act(() => void vi.advanceTimersByTime(600));
  fireEvent.pointerUp(text, { pointerType: "touch" });
  fireEvent.pointerLeave(text, { pointerType: "touch" });
  expect(screen.getByText("claude-sonnet-5-5-20260101")).toBeDefined();

  act(() => void vi.advanceTimersByTime(4100));
  expect(screen.queryByText("claude-sonnet-5-5-20260101")).toBeNull();
});
