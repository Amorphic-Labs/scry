// @vitest-environment node
import type { MetricResponseOutput, MetricValueOutput } from "@scry/api/model";
import { describe, expect, test } from "vite-plus/test";
import { gapLookItems, kindCounts, recordLookItems, unlinkedLookItems } from "./record-accounting";
import type { KindCounts } from "./record-accounting";

/** A count value named `name`. */
function count(name: string): MetricValueOutput {
  return { name, description: name, unit: "count", is_additive: true, empty_bucket: "zero" };
}

/** A totals answer of `metric` keeping `dimensions`, with `values` and one point per series. */
function totals(
  metric: string,
  dimensions: readonly string[],
  values: readonly MetricValueOutput[],
  series: ReadonlyArray<{ dimensions: Array<string | null>; values: Array<number | null> }>,
): MetricResponseOutput {
  return {
    metric,
    from: "2026-11-06T00:00:00Z",
    to: "2026-11-07T00:00:00Z",
    bucket: null,
    dimensions: [...dimensions],
    values: [...values],
    series: series.map((one) => ({
      dimensions: one.dimensions,
      points: [{ start: "2026-11-06T00:00:00Z", samples: 1, values: one.values }],
    })),
    next_page_token: null,
  };
}

test("reads each record kind's counts by dimension name, whatever their order", () => {
  const response = totals(
    "pipeline.record_outcomes",
    ["outcome", "record_kind", "harness_version", "stream", "harness"],
    [count("records")],
    [
      {
        dimensions: ["mapped", "attachment", "2.1.318", "claude-code.transcript", "claude-code"],
        values: [6163],
      },
      {
        dimensions: ["unmapped", "attachment", "2.1.318", "claude-code.transcript", "claude-code"],
        values: [41],
      },
    ],
  );

  expect(kindCounts(response)).toEqual([
    {
      key: JSON.stringify(["claude-code", "claude-code.transcript", "2.1.318", "attachment"]),
      harness: "claude-code",
      stream: "claude-code.transcript",
      harnessVersion: "2.1.318",
      recordKind: "attachment",
      counts: { mapped: 6163, duplicate: 0, skipped: 0, unmapped: 41, malformed: 0, oversized: 0 },
    },
  ]);
});

test("refuses an answer that lacks a dimension or value the page reads", () => {
  const withoutOutcome = totals(
    "pipeline.record_outcomes",
    ["harness", "stream", "harness_version", "record_kind"],
    [count("records")],
    [{ dimensions: ["claude-code", "claude-code.transcript", null, "user"], values: [3] }],
  );
  expect(() => kindCounts(withoutOutcome)).toThrow(
    "cannot read dimension outcome of metric pipeline.record_outcomes",
  );

  const forks = totals(
    "pipeline.orphan_forks",
    ["harness"],
    [count("sessions")],
    [{ dimensions: ["claude-code"], values: [3] }],
  );
  const gap = { label: "Fork without original", source: "sessions", detail: String };
  expect(() => gapLookItems(forks, { ...gap, value: "calls" })).toThrow(
    "cannot read count calls of metric pipeline.orphan_forks",
  );
  expect(gapLookItems(forks, { ...gap, value: "sessions" })).toEqual([
    {
      key: `Fork without original:${JSON.stringify(["claude-code", null])}`,
      severity: "gap",
      label: "Fork without original",
      harness: "claude-code",
      source: "sessions",
      detail: "3",
      target: { opens: "tab", tab: "records" },
      when: { occurrence: "range" },
    },
  ]);
});

test("lists each link kind with unlinked rows, and none without", () => {
  const unlinked = totals(
    "pipeline.unlinked_rows",
    ["kind"],
    [count("rows")],
    [
      { dimensions: ["attempt_of"], values: [4] },
      { dimensions: ["end_of"], values: [0] },
      { dimensions: ["root_session"], values: [2] },
    ],
  );

  expect(unlinkedLookItems(unlinked)).toEqual([
    {
      key: "Unlinked:attempt_of",
      severity: "gap",
      label: "Unlinked",
      harness: null,
      source: "attempt_of links",
      detail:
        "4 rows with no current attempt_of link to a parent row, so the views that follow that link miss them; some are abandoned requests, which no call follows, and rows whose session or turn hasn't settled yet count until it does",
      target: { opens: "tab", tab: "records" },
      when: { occurrence: "range" },
    },
    {
      key: "Unlinked:root_session",
      severity: "gap",
      label: "Unlinked",
      harness: null,
      source: "root_session links",
      detail:
        "2 rows with no current root_session link to a parent row, so the views that follow that link miss them; rows whose session or turn hasn't settled yet count until it does",
      target: { opens: "tab", tab: "records" },
      when: { occurrence: "range" },
    },
  ]);
});

describe("the look items for lost records", () => {
  const kind = (stream: string | null): KindCounts => ({
    key: JSON.stringify(["claude-code", stream, "2.1.318", "attachment"]),
    harness: "claude-code",
    stream,
    harnessVersion: "2.1.318",
    recordKind: "attachment",
    counts: { mapped: 10, duplicate: 0, skipped: 0, unmapped: 41, malformed: 3, oversized: 0 },
  });

  test("each opens its stream's panel and says when its records last were lost", () => {
    const lastMs = Date.parse("2026-11-06T18:00:00Z");
    const items = recordLookItems([kind("claude-code.transcript")], (_, outcome) =>
      outcome === "unmapped" ? lastMs : null,
    );
    expect(items.map(({ label, target, when }) => ({ label, target, when }))).toEqual([
      {
        label: "Unmapped",
        target: { opens: "source", stream: "claude-code.transcript" },
        when: { occurrence: "last", ms: lastMs },
      },
      {
        label: "Malformed",
        target: { opens: "source", stream: "claude-code.transcript" },
        when: { occurrence: "unknown" },
      },
    ]);
  });

  test("oversized records are a loss of their own, since only a placeholder reaches raw", () => {
    const oversized: KindCounts = {
      key: JSON.stringify(["codex", "codex.rollout", null, null]),
      harness: "codex",
      stream: "codex.rollout",
      harnessVersion: null,
      recordKind: null,
      counts: { mapped: 0, duplicate: 0, skipped: 0, unmapped: 0, malformed: 0, oversized: 3 },
    };
    const lastMs = Date.parse("2026-11-06T18:00:00Z");
    const items = recordLookItems([oversized], (_, outcome) =>
      outcome === "oversized" ? lastMs : null,
    );
    expect(
      items.map(({ severity, label, target, when }) => ({ severity, label, target, when })),
    ).toEqual([
      {
        severity: "loss",
        label: "Oversized",
        target: { opens: "source", stream: "codex.rollout" },
        when: { occurrence: "last", ms: lastMs },
      },
    ]);
    expect(items[0]?.detail).toMatch(/^3 unreadable records too large to collect/u);
  });

  test("records that name no stream open the Records tab, which holds their counts", () => {
    const [item] = recordLookItems([kind(null)], () => null);
    expect(item?.target).toEqual({ opens: "tab", tab: "records" });
  });
});
