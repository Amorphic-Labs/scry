// @vitest-environment node
import type { ChangeMarkerOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { changeEvents, changeMarksOf } from "./change-marks";

const AT = "2026-12-01T10:00:00Z";
const HOST = "00000000-0000-4000-8000-000000000001";

test("a version names its harness and what it replaced, a model its harness, each its hosts", () => {
  const markers: ChangeMarkerOutput[] = [
    {
      at: AT,
      harness: "codex",
      change: { kind: "harness_version", version: "0.172.0", previous: "0.171.0" },
      hosts: [{ host: HOST, name: "build-1", at: AT }],
    },
    {
      at: AT,
      harness: "claude-code",
      change: { kind: "model", model: "claude-sonnet-5-5" },
      hosts: [
        { host: HOST, name: "build-1", at: AT },
        { host: HOST.replace(/1$/u, "2"), name: null, at: "2026-12-02T10:00:00Z" },
      ],
    },
    {
      at: AT,
      harness: "codex",
      change: { kind: "model", model: "gpt-6.1-sol" },
      hosts: [{ host: HOST, name: null, at: AT }],
    },
  ];
  expect(changeEvents(markers)).toEqual([
    { timeMs: Date.parse(AT), label: "Codex 0.172.0", detail: "From 0.171.0, on build-1" },
    {
      timeMs: Date.parse(AT),
      label: "Sonnet 5.5",
      detail: "Claude Code's first calls, on 2 hosts",
    },
    {
      timeMs: Date.parse(AT),
      label: "GPT 6.1 Sol",
      detail: "Codex's first calls, on an unnamed host",
    },
  ]);
});

test("a failed refresh keeps the last good marks without a warning, and a cut list says so", () => {
  const marker: ChangeMarkerOutput = {
    at: AT,
    harness: "codex",
    change: { kind: "model", model: "gpt-6.1-sol" },
    hosts: [],
  };
  const read = (isTruncated: boolean) => ({
    status: "error" as const,
    error: null,
    failureReason: null,
    dataUpdatedAt: 1,
    refetch: async () => {
      throw new Error("this test doesn't refetch");
    },
    data: {
      status: 200 as const,
      headers: new Headers(),
      data: { markers: [marker], is_truncated: isTruncated },
    },
  });
  expect(changeMarksOf(read(false))).toEqual({
    events: [
      { timeMs: Date.parse(AT), label: "GPT 6.1 Sol", detail: "Codex's first calls, on 0 hosts" },
    ],
    caveat: null,
  });
  expect(changeMarksOf(read(true)).caveat).toEqual({ status: "truncated", markedCount: 1 });
});
