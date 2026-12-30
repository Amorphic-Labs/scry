// @vitest-environment node
import type { ReplayRunOutput } from "@scry/api/model";
import { describe, expect, test } from "vite-plus/test";
import { NO_VALUE } from "#/components/charts/format";
import { listedRuns, replaysSummary } from "./replay-runs";

/** A run started `hour` hours into the day, not ended unless `isEnded`. */
function run(id: string, hour: number, { isEnded }: { isEnded: boolean }): ReplayRunOutput {
  const startedAt = `2026-11-07T${String(hour).padStart(2, "0")}:00:00Z`;
  return {
    id,
    trigger: "all",
    owner: null,
    session_id: null,
    bumps: [],
    steps_done: 0,
    steps_total: null,
    started_at: startedAt,
    ended_at: isEnded ? startedAt : null,
    stall: null,
  };
}

/** The listed runs' ids. */
function listedIds(
  newest: readonly ReplayRunOutput[],
  unfinished: readonly ReplayRunOutput[],
): string[] {
  return listedRuns(newest, unfinished).map((listed) => listed.id);
}

describe("the runs the Replays tab lists", () => {
  const page = [run("p10", 10, { isEnded: true }), run("p8", 8, { isEnded: false })];

  test.each([
    { case: "the page alone", unfinished: [], ids: ["p10", "p8"] },
    {
      case: "an unfinished run older than the page, after it",
      unfinished: [run("u3", 3, { isEnded: false })],
      ids: ["p10", "p8", "u3"],
    },
    {
      // The lag can answer a run the page's last read hadn't started yet.
      case: "an unfinished run newer than the page, before it",
      unfinished: [run("u12", 12, { isEnded: false })],
      ids: ["u12", "p10", "p8"],
    },
    {
      case: "unfinished runs on both sides of a page run, by their start",
      unfinished: [run("u3", 3, { isEnded: false }), run("u9", 9, { isEnded: false })],
      ids: ["p10", "u9", "p8", "u3"],
    },
    {
      case: "a run in both, once",
      unfinished: [run("p8", 8, { isEnded: false }), run("u3", 3, { isEnded: false })],
      ids: ["p10", "p8", "u3"],
    },
    {
      case: "a page run before an unfinished run that started at the same time",
      unfinished: [run("u10", 10, { isEnded: false })],
      ids: ["p10", "u10", "p8"],
    },
  ])("lists $case", ({ unfinished, ids }) => {
    expect(listedIds(page, unfinished)).toEqual(ids);
  });

  test("shows a run in both as the page has it", () => {
    const [listed] = listedRuns(
      [run("r", 8, { isEnded: true })],
      [run("r", 8, { isEnded: false })],
    );
    expect(listed?.ended_at).not.toBeNull();
  });
});

describe("the Replays tab's state in the bar when the lag can't be read", () => {
  const statuses = { replays: "success", lag: "error" } as const;

  test("is unknown when the page holds no running run, since an older one may run", () => {
    const page = [run("p10", 10, { isEnded: true })];
    expect(replaysSummary(page, statuses)).toEqual({ status: "unknown" });
  });

  test("names the page's running run's steps, since it is the newest running", () => {
    const page = [run("p10", 10, { isEnded: true }), run("p8", 8, { isEnded: false })];
    expect(replaysSummary(page, statuses)).toEqual({
      status: "known",
      level: "healthy",
      figure: `0 of ${NO_VALUE}`,
    });
  });
});
