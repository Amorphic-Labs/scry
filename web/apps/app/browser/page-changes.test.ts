// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { namesPage } from "./page-changes";

test("the Pages line names complete pages, independent of case and line endings", () => {
  const body = "Fix Session links\r\n\r\nPages: Home, sessions\r\nChecked Usage";
  expect(namesPage(body, "Home")).toBe(true);
  expect(namesPage(body, "Sessions")).toBe(true);
  expect(namesPage(body, "Session")).toBe(false);
  expect(namesPage(body, "Usage")).toBe(false);
  expect(namesPage("", "Home")).toBe(false);
  expect(namesPage("Pages: *", "Tools")).toBe(false);
  expect(namesPage("Pages:\nUsage", "Usage")).toBe(false);
  expect(namesPage("Pages: Home\nPages: Usage", "Usage")).toBe(false);
  expect(namesPage("Pages: Home, $(false), Session", "Session")).toBe(true);
});
