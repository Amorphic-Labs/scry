// @vitest-environment node
import { describe, expect, test } from "vite-plus/test";
import { personRequest, withIdentity } from "./settings-form";

describe("a person", () => {
  test("needs a name", () => {
    expect(personRequest({ name: " ", identities: [] })).toEqual({
      outcome: "invalid",
      errors: new Map([["name", "Enter the person's name"]]),
    });
  });

  test("sends their name trimmed with their identities, none included", () => {
    const identities = [{ identity_kind: "email", identity: "ada@example.com" }] as const;
    expect(
      [identities, []].map((listed) => personRequest({ name: " Ada ", identities: listed })),
    ).toEqual([
      { outcome: "valid", request: { name: "Ada", identities } },
      { outcome: "valid", request: { name: "Ada", identities: [] } },
    ]);
  });
});

describe("an identity added to a person", () => {
  const ada = { identity_kind: "email", identity: "ada@example.com" } as const;

  test("is trimmed and added after the others", () => {
    expect(withIdentity([ada], { identity_kind: "host", identity: " build-01 " })).toEqual({
      outcome: "valid",
      identities: [ada, { identity_kind: "host", identity: "build-01" }],
    });
  });

  test("is added once, but a same value of another kind is another identity", () => {
    expect(withIdentity([ada], { identity_kind: "email", identity: " ada@example.com" })).toEqual({
      outcome: "valid",
      identities: [ada],
    });
    expect(withIdentity([ada], { identity_kind: "account", identity: "ada@example.com" })).toEqual({
      outcome: "valid",
      identities: [ada, { identity_kind: "account", identity: "ada@example.com" }],
    });
  });

  const HOST_ID = "0190f1d2-6a3b-7c4d-8e5f-0000000000aa";

  // The forms the API's `uuid` crate reads a host id in, and near misses it refuses.
  test.each([
    ["lower-cases a hyphenated host id", " 0190F1D2-6A3B-7C4D-8E5F-0000000000AA ", HOST_ID],
    ["hyphenates a host id of 32 digits", "0190f1d26a3b7c4d8e5f0000000000aa", HOST_ID],
    ["unwraps a braced host id", "{0190F1D2-6A3B-7C4D-8E5F-0000000000AA}", HOST_ID],
    ["unwraps a host id's URN", "URN:UUID:0190f1d2-6a3b-7c4d-8e5f-0000000000aa", HOST_ID],
    ["keeps a host that is no host id as typed", "Build-01", "Build-01"],
    [
      "keeps a host id with an unmatched brace as typed",
      "0190F1D2-6A3B-7C4D-8E5F-0000000000AA}",
      "0190F1D2-6A3B-7C4D-8E5F-0000000000AA}",
    ],
    [
      "keeps a braced host id of 32 digits as typed",
      "{0190f1d26a3b7c4d8e5f0000000000aa}",
      "{0190f1d26a3b7c4d8e5f0000000000aa}",
    ],
  ])("%s, as the API reads a host", (_case, typed, stored) => {
    expect(withIdentity([], { identity_kind: "host", identity: typed })).toEqual({
      outcome: "valid",
      identities: [{ identity_kind: "host", identity: stored }],
    });
  });

  test("lists a host id once however it is typed, and keeps another kind's case", () => {
    const host = { identity_kind: "host", identity: HOST_ID } as const;
    expect(
      withIdentity([host], { identity_kind: "host", identity: HOST_ID.toUpperCase() }),
    ).toEqual({ outcome: "valid", identities: [host] });
    expect(withIdentity([], { identity_kind: "account", identity: "Ada@Example.com" })).toEqual({
      outcome: "valid",
      identities: [{ identity_kind: "account", identity: "Ada@Example.com" }],
    });
  });

  test("needs a value", () => {
    expect(withIdentity([], { identity_kind: "email", identity: "  " })).toEqual({
      outcome: "invalid",
      message: "Enter the identity to add",
    });
  });
});
