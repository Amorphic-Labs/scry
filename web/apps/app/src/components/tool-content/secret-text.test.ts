// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { textParts } from "./secret-text";

test("a text splits into its plain runs and its secret placeholders, in order", () => {
  expect(textParts("a [secret:github-pat:0] b [secret:generic-api-key:12]")).toEqual([
    { kind: "text", text: "a " },
    { kind: "secret", text: "[secret:github-pat:0]", rule: "github-pat", index: 0 },
    { kind: "text", text: " b " },
    { kind: "secret", text: "[secret:generic-api-key:12]", rule: "generic-api-key", index: 12 },
  ]);
  expect(textParts("no secret, [secret:not one] or [secret:x:y]")).toEqual([
    { kind: "text", text: "no secret, [secret:not one] or [secret:x:y]" },
  ]);
  expect(textParts("")).toEqual([]);
});
