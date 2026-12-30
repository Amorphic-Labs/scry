// @vitest-environment node
import { NetworkError } from "@scry/api/fetch";
import { describe, expect, test } from "vite-plus/test";
import { describeError, problemFieldErrors } from "./problem";

describe("a failed request's errors", () => {
  const fields = new Map([
    ["identity", "identity"],
    ["person", "person"],
  ] as const);

  test("show on the fields a 422 names, and the rest on the form", () => {
    const errors = problemFieldErrors(
      {
        type: "/problems/validation",
        title: "Invalid body",
        status: 422,
        detail: null,
        errors: [
          { field: "/person", message: "is too long" },
          { field: "/is_shared", message: "only an account can be shared" },
        ],
      },
      { fields, form: "form" },
    );
    expect(errors).toEqual(
      new Map([
        ["person", "is too long"],
        ["form", "only an account can be shared"],
      ]),
    );
  });

  test("show a problem without field errors on the form, and a body that isn't one plainly", () => {
    expect(
      problemFieldErrors(
        { type: "/problems/x", title: "Server error", status: 500, detail: "store down" },
        { fields, form: "form" },
      ),
    ).toEqual(new Map([["form", "Server error: store down"]]));
    expect(problemFieldErrors(undefined, { fields, form: "form" })).toEqual(
      new Map([["form", "The scry API didn't answer; try again"]]),
    );
  });
});

test.each<{ name: string; error: Error; message: string }>([
  {
    name: "a lost connection",
    error: new NetworkError("Failed to fetch"),
    message: "Can't reach scry.",
  },
  {
    name: "a page's render crash",
    error: new TypeError("Cannot read properties of undefined (reading 'title')"),
    message: "Something went wrong.",
  },
  { name: "a plain error", error: new Error("boom"), message: "Something went wrong." },
])("describeError reads $name as $message", ({ error, message }) => {
  expect(describeError(error)).toEqual({ message, detail: error.message });
});
