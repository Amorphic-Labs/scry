// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { displayTag } from "./display-tag";

test("inspector labels distinguish built-in tools and preserve custom identifiers", () => {
  expect(displayTag("builtin")).toBe("Built-in");
  expect(displayTag("user_temporary")).toBe("User temporary");
  expect(displayTag("sdk-api")).toBe("SDK API");
  expect(displayTag("workspace:MyTool")).toBe("workspace:MyTool");
});
