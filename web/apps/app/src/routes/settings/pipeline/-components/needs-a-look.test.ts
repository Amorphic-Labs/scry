// @vitest-environment node
import type { MetricResponseOutput, PipelineLagOutput } from "@scry/api/model";
import { describe, expect, test } from "vite-plus/test";
import type { HealthAlert } from "./health-alerts";
import { alertLookItems, lookItems, loopLookItems } from "./needs-a-look";
import type { KindCounts } from "./record-accounting";

const READ_MS = Date.parse("2026-12-08T09:00:00Z");

/** A lag with one passing and one failing cursor, and one passing and one failing settle loop. */
const LAG: PipelineLagOutput = {
  lag_rows: 0,
  normalizer_inputs: [],
  cursors: [
    {
      consumer: "test.linker",
      version: 1,
      table: "core_message",
      pass: "live",
      rows: 0,
      rows_error: null,
      failing_since: null,
      last_error: null,
    },
    {
      consumer: "test/scan",
      version: null,
      table: "raw_otel_logs",
      pass: "live",
      rows: null,
      rows_error: null,
      failing_since: "2026-12-08T08:00:00Z",
      last_error: "cannot read the range's raw records",
    },
  ],
  settle_loops: [
    { consumer: "test.linker", version: 1, failing_since: null, last_error: null },
    {
      consumer: "test.run_hash",
      version: 2,
      failing_since: "2026-11-23T20:52:00Z",
      last_error: "cannot link 2 of the 2 due units, the last unit 01234567",
    },
  ],
  freshness: [],
  freshness_errors: [],
  replays: [],
  counting_start: null,
};

describe("loopLookItems", () => {
  test("lists each failing cursor and settle loop, with when it began failing in the zone and its error", () => {
    const items = loopLookItems(LAG, { readMs: READ_MS, timeZone: "America/Los_Angeles" });
    const failing = { severity: "gap", label: "Loop failing", harness: null };
    const target = { opens: "tab", tab: "self" };
    const when = { occurrence: "last", ms: READ_MS };
    expect(items).toEqual([
      {
        key: "loop:test/scan live on raw_otel_logs",
        ...failing,
        source: "test/scan live on raw_otel_logs",
        detail: "Every pass has failed since Dec 8, 00:00: cannot read the range's raw records",
        target,
        when,
      },
      {
        key: "loop:test.run_hash v2 settle",
        ...failing,
        source: "test.run_hash v2 settle",
        detail:
          "Every pass has failed since Nov 23, 12:52: cannot link 2 of the 2 due units, the last unit 01234567",
        target,
        when,
      },
    ]);
  });

  test("lists nothing while every loop's latest pass passed", () => {
    const passing = {
      ...LAG,
      cursors: LAG.cursors.slice(0, 1),
      settle_loops: LAG.settle_loops.slice(0, 1),
    };
    expect(loopLookItems(passing, { readMs: READ_MS, timeZone: "UTC" })).toEqual([]);
  });
});

/** Three forked Claude Code sessions whose original scry never captured. */
const ORPHAN_FORKS: MetricResponseOutput = {
  metric: "pipeline.orphan_forks",
  from: "2026-12-07T09:00:00Z",
  to: "2026-12-08T09:00:00Z",
  bucket: null,
  dimensions: ["harness"],
  values: [
    {
      name: "sessions",
      description: "sessions",
      unit: "count",
      is_additive: true,
      empty_bucket: "zero",
    },
  ],
  series: [
    {
      dimensions: ["claude-code"],
      points: [{ start: "2026-12-07T09:00:00Z", samples: 1, values: [3] }],
    },
  ],
  next_page_token: null,
};

/** The alert of a full state disk, which no other read of the page shows, firing. */
const DISK_ALERT: HealthAlert = {
  monitor_id: "00000000-0000-4000-8000-000000000017",
  name: "Agent state disk low",
  category: "resource",
  subject: "monitor:00000000-0000-4000-8000-000000000017",
  fingerprint: null,
  state: {
    kind: "firing",
    alert_id: "00000000-0000-4000-8000-0000000000a1",
    severity: "warning",
    target: { kind: "group", group: [{ dimension: "host", value: "host-1" }] },
    unit: "bytes",
    value: 1,
    fired_at: "2026-12-08T08:00:00Z",
  },
};

test("alertLookItems lists each alert the health dot names, opening its monitor", () => {
  expect(alertLookItems([DISK_ALERT], "America/Los_Angeles")).toEqual([
    {
      key: "alert:00000000-0000-4000-8000-0000000000a1",
      severity: "gap",
      label: "Agent state disk low",
      harness: null,
      source: "host-1",
      detail: "Firing since Dec 8, 00:00",
      target: { opens: "monitor", monitorId: "00000000-0000-4000-8000-000000000017" },
      when: { occurrence: "last", ms: Date.parse("2026-12-08T08:00:00Z") },
    },
  ]);
});

describe("lookItems", () => {
  test("leads with each alert, then the lost records, then each failing loop before the other gaps", () => {
    const transcript: KindCounts = {
      key: "claude-code.transcript",
      harness: "claude-code",
      stream: "claude-code.transcript",
      harnessVersion: "2.1.318",
      recordKind: "attachment",
      counts: { mapped: 10, duplicate: 0, skipped: 0, unmapped: 4, malformed: 0, oversized: 0 },
    };
    const items = lookItems({
      alerts: [DISK_ALERT],
      lag: LAG,
      lagReadMs: READ_MS,
      timeZone: "UTC",
      kinds: [transcript],
      rangeHistories: null,
      sourceGroups: null,
      forks: ORPHAN_FORKS,
      calls: null,
      unlinked: null,
    });
    expect(items.map(({ severity, label }) => ({ severity, label }))).toEqual([
      { severity: "gap", label: "Agent state disk low" },
      { severity: "loss", label: "Unmapped" },
      { severity: "gap", label: "Loop failing" },
      { severity: "gap", label: "Loop failing" },
      { severity: "gap", label: "Fork without original" },
    ]);
  });
});
