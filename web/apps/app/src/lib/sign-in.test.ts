import { renderHook, act } from "@testing-library/react";
import { expect, test } from "vite-plus/test";
import { checkSignedOut, useIsSignedOut } from "./sign-in";

test("only the server's 401 shows the sign-in page", () => {
  const { result } = renderHook(useIsSignedOut);
  const fail = (status: number) =>
    act(() => checkSignedOut(Object.assign(new Error("refused"), { status })));
  fail(403);
  act(() => checkSignedOut(new Error("no answer")));
  expect(result.current).toBe(false);
  fail(401);
  expect(result.current).toBe(true);
});
