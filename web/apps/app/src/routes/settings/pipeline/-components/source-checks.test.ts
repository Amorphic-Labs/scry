// @vitest-environment node
import type { PipelineLagOutput, StreamFreshness } from "@scry/api/model";
import { describe, expect, test } from "vite-plus/test";
import type { OutcomeHistories } from "./outcome-history";
import {
  checkDetail,
  checkLabel,
  newerVersion,
  quietLookItems,
  streamGroups,
} from "./source-checks";

const HOUR_MS = 3_600_000;

/** A lag that read every raw table and names no stream. */
const LAG: PipelineLagOutput = {
  lag_rows: 0,
  normalizer_inputs: [],
  settle_loops: [],
  cursors: [],
  freshness: [],
  freshness_errors: [],
  replays: [],
  counting_start: null,
};

/** Claude Code's transcripts' mapped records per 4-hour bucket from `firstMs`, cut in `timeZone`. */
function transcripts(
  firstMs: number,
  records: readonly number[],
  timeZone: string,
): OutcomeHistories {
  return {
    times: records.map((_, index) => firstMs + index * 4 * HOUR_MS),
    bucket: { count: 4, unit: "hour", time_zone: timeZone },
    histories: [
      {
        harness: "claude-code",
        stream: "claude-code.transcript",
        harnessVersion: "2.1.318",
        outcome: "mapped",
        records,
      },
    ],
  };
}

/** The transcripts' records per calendar day. */
function dailyRecords(histories: OutcomeHistories): readonly number[] | undefined {
  return streamGroups(histories, LAG)[0]?.streams[0]?.dailyRecords;
}

describe("a stream's records per day", () => {
  test("retains the served buckets for inline activity while conserving the daily counts", () => {
    const history = transcripts(Date.parse("2026-11-05T07:00:00Z"), [1, 2, 3, 4], "Asia/Tokyo");
    const stream = streamGroups(history, LAG)[0]?.streams[0];
    expect(stream?.bucketRecords).toEqual([1, 2, 3, 4]);
    expect(stream?.dailyRecords).toEqual([3, 7]);
    expect(stream?.records).toBe(10);
  });
  test("splits at midnight in the read's zone, not UTC's", () => {
    // 16:00 and 20:00 on Nov 5 in Tokyo, then 00:00 and 04:00 on Nov 6, all on Nov 5 in UTC.
    const histories = transcripts(Date.parse("2026-11-05T07:00:00Z"), [1, 2, 3, 4], "Asia/Tokyo");
    expect(dailyRecords(histories)).toEqual([3, 7]);
  });

  test("gives 7 days that don't start at midnight 8 days, the first and last partial", () => {
    // The 43 buckets from 08:00 on Oct 31 to 08:00 on Nov 7.
    const records = Array.from({ length: 43 }, () => 1);
    const histories = transcripts(Date.parse("2026-10-31T08:00:00Z"), records, "UTC");
    expect(dailyRecords(histories)).toEqual([4, 6, 6, 6, 6, 6, 6, 3]);
  });
});

test("judges a harness's streams against the stream its roles name its session log", () => {
  const nowMs = Date.parse("2026-11-07T12:00:00Z");
  const newestRow = (
    stream: string,
    minutes: number,
    role: StreamFreshness["role"],
  ): StreamFreshness => ({
    stream,
    newest: new Date(nowMs - minutes * 60_000).toISOString(),
    role,
  });
  const histories: OutcomeHistories = {
    times: [nowMs],
    bucket: { count: 4, unit: "hour", time_zone: "UTC" },
    histories: [],
  };
  // A log stream whose name says nothing of its role, a stream named like a log that isn't one,
  // and a custom source and a stream the harness no longer lists, each an hour behind the log.
  const lag: PipelineLagOutput = {
    ...LAG,
    freshness: [
      newestRow("claude-code.sessions", 1, "session_log"),
      newestRow("claude-code.transcript", 60, "otel"),
      newestRow("claude-code.usage", 60, "custom"),
      newestRow("claude-code.unlisted", 60, null),
    ],
  };
  const groups = streamGroups(histories, lag);
  const [group] = groups;
  expect(group?.streams.map(({ stream, check }) => [stream, check.status])).toEqual([
    ["claude-code.sessions", "listening"],
    ["claude-code.transcript", "quiet"],
    ["claude-code.unlisted", "listening"],
    ["claude-code.usage", "listening"],
  ]);

  // The quiet stream opens its panel, and names how far it trails the log and when it last wrote.
  expect(quietLookItems(groups)).toEqual([
    {
      key: "quiet:claude-code.transcript",
      severity: "gap",
      label: "Not received in a while",
      harness: "claude-code",
      source: "claude-code.transcript",
      detail: "Its newest record trails Claude Code's session log by 59 min",
      target: { opens: "source", stream: "claude-code.transcript" },
      when: { occurrence: "last", ms: nowMs - 60 * 60_000 },
    },
  ]);
});

test("reads a stream with oversized records as losing them, since their facts never reach core", () => {
  const nowMs = Date.parse("2026-11-07T12:00:00Z");
  const history = (outcome: "mapped" | "oversized", records: number) => ({
    harness: "codex" as const,
    stream: "codex.rollout",
    harnessVersion: "0.166.0",
    outcome,
    records: [records],
  });
  const histories: OutcomeHistories = {
    times: [nowMs],
    bucket: { count: 4, unit: "hour", time_zone: "UTC" },
    histories: [history("mapped", 5), history("oversized", 3)],
  };
  const check = streamGroups(histories, LAG)[0]?.streams[0]?.check;
  expect(check).toEqual({ status: "losing", unmapped: 0, malformed: 0, oversized: 3 });
  if (check === undefined) throw new Error("the stream has no check");
  expect(checkLabel(check)).toBe("0 unmapped, 0 malformed, 3 oversized");
});

test("words a quiet check by how far it trails, for a harness's stream and a connector's", () => {
  const check = { status: "quiet", behindMs: 2 * HOUR_MS } as const;
  expect(checkDetail(check, "codex")).toBe("Its newest record trails Codex's session log by 2 h");
  expect(checkDetail(check, null)).toContain("its harness's session log by");
});

test.each([
  { a: "2.1.318", b: "2.1.99", newer: "2.1.318" },
  { a: "1.0", b: "1.0.1", newer: "1.0.1" },
  { a: "2.0.0", b: "2.0.0", newer: "2.0.0" },
  // A release ranks above its prereleases, whichever comes first.
  { a: "0.166.0-alpha.1", b: "0.166.0", newer: "0.166.0" },
  { a: "0.166.0", b: "0.166.0-alpha.1", newer: "0.166.0" },
  // Prereleases rank by their numbers too, and any release of a newer core outranks them.
  { a: "0.166.0-alpha.2", b: "0.166.0-alpha.10", newer: "0.166.0-alpha.10" },
  { a: "0.167.0-alpha.1", b: "0.166.0", newer: "0.167.0-alpha.1" },
  { a: null, b: "1.0", newer: "1.0" },
  { a: "1.0", b: null, newer: "1.0" },
  { a: null, b: null, newer: null },
])("ranks $b against $a as semver does", ({ a, b, newer }) => {
  expect(newerVersion(a, b)).toBe(newer);
});
