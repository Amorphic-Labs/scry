// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { folderName } from "./folder-name";

test("a folder reads as its last segment, and the filesystem root as itself", () => {
  expect(folderName("/work/scry/")).toBe("scry");
  expect(folderName("relative")).toBe("relative");
  expect(folderName("/")).toBe("/");
});
