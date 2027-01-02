import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { GitTrack } from "./git-track";

afterEach(() => {
  cleanup();
});

const SPAN = { startMs: 0, endMs: 100_000 };

test.each([
  { name: "before the first step", atMs: -30_000, label: "before the first step" },
  { name: "within the steps", atMs: 60_000, label: "at +1 m 00 s" },
])("a pull request named $name says when", ({ atMs, label }) => {
  render(
    <GitTrack
      marks={[
        {
          kind: "pull_request",
          key: "pr",
          atMs,
          url: "https://example.com/acme/notes/pull/72",
          label: "Pull request acme/notes #72",
        },
      ]}
      span={SPAN}
      drawn={SPAN}
      onJump={() => undefined}
    />,
  );
  expect(screen.getByRole("link", { name: `Pull request acme/notes #72 ${label}` })).toBeDefined();
});

test("a pull request whose address the app may not open is a mark and no link", () => {
  render(
    <GitTrack
      marks={[
        {
          kind: "pull_request",
          key: "pr",
          atMs: 60_000,
          url: "javascript:alert(1)//acme/notes/pull/72",
          label: "Pull request acme/notes #72",
        },
      ]}
      span={SPAN}
      drawn={SPAN}
      onJump={() => undefined}
    />,
  );
  expect(screen.queryByRole("link")).toBeNull();
  const mark = screen.getByRole("button", { name: "Pull request acme/notes #72 at +1 m 00 s" });
  expect(mark.getAttribute("aria-disabled")).toBe("true");
});

test("a zoomed Git track draws only the marks inside it, placed on it and timed from the session's start", () => {
  render(
    <GitTrack
      marks={[30_000, 60_000].map((atMs) => ({
        kind: "pull_request",
        key: String(atMs),
        atMs,
        url: `https://example.com/acme/notes/pull/${String(atMs)}`,
        label: `Pull request ${String(atMs)}`,
      }))}
      span={SPAN}
      drawn={{ startMs: 50_000, endMs: 70_000 }}
      onJump={() => undefined}
    />,
  );
  expect(screen.queryByRole("link", { name: /^Pull request 30000/u })).toBeNull();
  const shown = screen.getByRole("link", { name: "Pull request 60000 at +1 m 00 s" });
  expect(shown.style.getPropertyValue("--at")).toBe("50%");
});
