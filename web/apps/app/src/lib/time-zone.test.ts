// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { metricTimeZone } from "./time-zone";

const INSTALL = ["UTC", "America/Los_Angeles"];

test("a metric query names the reader's browser zone when the install lists it", () => {
  expect(metricTimeZone(INSTALL, ["America/Los_Angeles"])).toBe("America/Los_Angeles");
});

test("a metric query names the install's first zone when the browser's isn't listed", () => {
  expect(metricTimeZone(INSTALL, ["Europe/Berlin"])).toBe("UTC");
  expect(metricTimeZone(["America/Los_Angeles", "UTC"], ["Europe/Berlin"])).toBe(
    "America/Los_Angeles",
  );
});

test("a listed pick wins over the browser's zone, and an unlisted one is passed over", () => {
  expect(metricTimeZone(INSTALL, ["UTC", "America/Los_Angeles"])).toBe("UTC");
  expect(metricTimeZone(INSTALL, ["Asia/Kathmandu", "America/Los_Angeles"])).toBe(
    "America/Los_Angeles",
  );
});

test("picking a metric zone from an empty list is a bug", () => {
  expect(() => metricTimeZone([], ["UTC"])).toThrow(
    "cannot pick a metric time zone from an empty list",
  );
});
