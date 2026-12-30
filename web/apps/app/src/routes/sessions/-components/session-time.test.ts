// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { NO_VALUE } from "#/components/charts/format";
import { momentText, spanDurationText, spanEndText, startedText } from "./session-time";

// Local times, so the expected text holds in any time zone.
const at = (day: number, hour: number, minute: number) =>
  new Date(2026, 10, day, hour, minute).toISOString();
const START = at(3, 17, 20);
const NOW_MS = new Date(2026, 10, 7, 9, 0).getTime();
const ENDED = { isRunning: false, nowMs: NOW_MS };

test("an end on the start's day reads its time alone, on another day its date", () => {
  const sameDay = { start: START, end: at(3, 23, 5), last_activity_at: null };
  const later = { start: START, end: at(6, 20, 43), last_activity_at: null };
  expect(spanEndText(sameDay, ENDED)).toBe("23:05");
  expect(spanEndText(later, ENDED)).toBe("Nov 6, 20:43");
  expect(spanDurationText(later, ENDED)).toBe("75 h 23 m");
});

test("a moment names its year only outside the current year", () => {
  const startMs = Date.parse(START);
  expect(momentText(startMs, NOW_MS)).toBe("Nov 3, 17:20");
  expect(momentText(startMs, new Date(2027, 0, 2).getTime())).toBe("Nov 3, 2026, 17:20");
});

test("a running span reads so far and now; a stopped one with no end names its last activity", () => {
  const unended = { start: START, end: null, last_activity_at: at(3, 18, 20) };
  expect(spanDurationText(unended, { isRunning: true })).toBe("1 h 00 m so far");
  expect(spanEndText(unended, { isRunning: true, nowMs: NOW_MS })).toBe("now");
  expect(spanDurationText(unended, ENDED)).toBe("1 h 00 m");
  expect(spanEndText(unended, ENDED)).toBe("last active 18:20");
  expect(spanEndText({ ...unended, last_activity_at: null }, ENDED)).toBe(NO_VALUE);
});

test("a stopped session needs an end or later activity to measure its duration", () => {
  const point = { start: START, end: null, last_activity_at: START };
  expect(spanDurationText(point, ENDED)).toBe(NO_VALUE);
  expect(spanDurationText({ ...point, last_activity_at: null }, ENDED)).toBe(NO_VALUE);
  expect(spanDurationText({ ...point, end: START }, ENDED)).toBe("0 ms");
});

test("activity after the end lengthens the duration", () => {
  const session = { start: START, end: at(3, 18, 20), last_activity_at: at(3, 19, 20) };
  expect(spanDurationText(session, ENDED)).toBe("2 h 00 m");
});

test("a start within a day reads its age, an older one its day, with its year from another year", () => {
  const nowMs = Date.parse(at(7, 9, 0));
  const ago = (ms: number) => startedText(nowMs - ms, nowMs);
  expect(ago(-5_000)).toBe("just now");
  expect(ago(59_999)).toBe("just now");
  expect(ago(12 * 60_000 + 59_000)).toBe("12 min ago");
  expect(ago(5 * 3_600_000 + 59 * 60_000)).toBe("5 h ago");
  expect(ago(24 * 3_600_000)).toBe("Nov 6");
  expect(startedText(Date.parse(START), new Date(2027, 0, 2).getTime())).toBe("Nov 3, 2026");
});
