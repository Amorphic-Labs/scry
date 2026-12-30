// @vitest-environment node
import type { MetricResponseOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { DEFAULT_SPEND_BASIS } from "#/lib/billing";
import { costAmounts, toolChartLines, toolFigureIds, toolFigureOf } from "./tool-page-figures";
import type { FigureSourceReads } from "./tool-page-figures";
import { scopeOf } from "./tool-page-queries";

const SCOPE = scopeOf({ kind: "builtin", name: "Bash" });
const FROM = "2026-11-01T00:00:00Z";
const BUCKET = { count: 4, unit: "hour", time_zone: "UTC" } as const;

/** A bucketed answer: one series per harness and billing kind, a point per bucket. */
function buckets(
  rows: ReadonlyArray<{
    harness: string;
    billingKind?: string;
    values: number[];
    measured?: number[];
    unpriced?: number[];
  }>,
  value = "call_count",
): MetricResponseOutput {
  const hasBilling = rows.some((row) => row.billingKind !== undefined);
  return {
    metric: "tools.test",
    bucket: BUCKET,
    dimensions: hasBilling ? ["harness", "billing_kind"] : ["harness"],
    from: FROM,
    to: "2026-11-02T00:00:00Z",
    next_page_token: null,
    values: [
      { name: value, description: value, unit: "count", empty_bucket: "zero", is_additive: true },
      ...(value === "context_tokens" || value === "cost_estimated"
        ? [
            {
              name: "measured_call_count",
              description: "Distinct measured calls",
              unit: "count" as const,
              empty_bucket: "zero" as const,
              is_additive: false,
            },
          ]
        : []),
      ...(value === "cost_estimated"
        ? [
            {
              name: "unpriced_call_count",
              description: "Distinct unpriced calls",
              unit: "count" as const,
              empty_bucket: "zero" as const,
              is_additive: false,
            },
          ]
        : []),
    ],
    series: rows.map((row) => ({
      dimensions: hasBilling ? [row.harness, row.billingKind ?? null] : [row.harness],
      points: row.values.map((count, index) => ({
        start: `2026-11-01T0${index * 4}:00:00Z`,
        samples: 1,
        values: [
          count,
          ...(value === "context_tokens" || value === "cost_estimated"
            ? [row.measured?.[index] ?? 1]
            : []),
          ...(value === "cost_estimated" ? [row.unpriced?.[index] ?? 0] : []),
        ],
      })),
    })),
  };
}

test("a tool shows the tiles its metrics serve: waits for built-in tools and servers, context and cost for what results are measured", () => {
  expect(toolFigureIds(scopeOf({ kind: "builtin", name: "Bash" }))).toEqual([
    "calls",
    "failures",
    "p95",
    "waits",
    "context",
    "cost",
  ]);
  expect(toolFigureIds(scopeOf({ kind: "skill", name: "pr" }))).toEqual([
    "calls",
    "failures",
    "p95",
    "context",
    "cost",
  ]);
  expect(toolFigureIds(scopeOf({ kind: "shell", name: "git status" }))).toEqual([
    "calls",
    "failures",
    "p95",
    "context",
    "cost",
  ]);
});

test("shared cost charts preserve an unpriced gap beside a genuinely priced zero", () => {
  const lines = toolChartLines(
    "cost",
    scopeOf({ kind: "shell", name: "git" }),
    {
      current: buckets(
        [
          {
            harness: "codex",
            billingKind: "unknown",
            values: [0, 0],
            measured: [1, 1],
            unpriced: [1, 0],
          },
        ],
        "cost_estimated",
      ),
      previous: undefined,
    },
    null,
    DEFAULT_SPEND_BASIS,
  );
  expect(lines.series[0]).toMatchObject({ values: [null, 0], overall: 0 });
  const unknown = toolChartLines(
    "cost",
    SCOPE,
    {
      current: buckets(
        [
          {
            harness: "codex",
            billingKind: "unknown",
            values: [0, 0],
            measured: [1, 1],
            unpriced: [1, 1],
          },
        ],
        "cost_estimated",
      ),
      previous: undefined,
    },
    null,
    DEFAULT_SPEND_BASIS,
  );
  expect(unknown.series[0]).toMatchObject({ values: [null, null] });
  expect(unknown.series[0]).not.toHaveProperty("overall");
});

test("a cost's billing kinds add up to a harness's line, and the legend value is the line's sum", () => {
  const lines = toolChartLines(
    "cost",
    SCOPE,
    {
      current: buckets(
        [
          { harness: "claude-code", billingKind: "metered", values: [1, 2] },
          { harness: "claude-code", billingKind: "included", values: [3, 4] },
        ],
        "cost_estimated",
      ),
      previous: undefined,
    },
    null,
    DEFAULT_SPEND_BASIS,
  );
  expect(lines.series).toHaveLength(1);
  expect(lines.series[0]).toMatchObject({ id: "claude-code", values: [4, 6], overall: 10 });
});

test.each([
  { basis: "total", values: [4, 6] },
  { basis: "spent", values: [1, 2] },
  { basis: "plan_value", values: [3, 4] },
] as const)(
  "a cost's line under $basis adds only the billing kinds it counts",
  ({ basis, values }) => {
    const lines = toolChartLines(
      "cost",
      SCOPE,
      {
        current: buckets(
          [
            { harness: "claude-code", billingKind: "metered", values: [1, 2] },
            { harness: "claude-code", billingKind: "included", values: [3, 4] },
          ],
          "cost_estimated",
        ),
        previous: undefined,
      },
      null,
      basis,
    );
    expect(lines.series).toEqual([expect.objectContaining({ id: "claude-code", values })]);
  },
);

test("the compared period draws dashed in its harness's color, and a harness only it has gets a line at zero", () => {
  const lines = toolChartLines(
    "calls",
    SCOPE,
    {
      current: buckets([{ harness: "claude-code", values: [5, 6] }]),
      previous: buckets([
        { harness: "claude-code", values: [1, 2] },
        { harness: "codex", values: [3, 4] },
      ]),
    },
    "Previous period",
    DEFAULT_SPEND_BASIS,
  );
  expect(lines.series.map((line) => line.id)).toEqual([
    "claude-code",
    "codex",
    "claude-code-previous",
    "codex-previous",
  ]);
  expect(lines.series.find((line) => line.id === "codex")?.values).toEqual([0, 0]);
  expect(lines.series.find((line) => line.id === "codex-previous")).toMatchObject({
    name: "Codex, previous period",
    reference: { seriesId: "codex" },
    values: [3, 4],
    overall: 7,
  });
});

test("a percentile's line has no legend value, since its buckets don't add up", () => {
  const lines = toolChartLines(
    "p95",
    SCOPE,
    {
      current: buckets([{ harness: "codex", values: [5, 6] }], "duration_ms_p95"),
      previous: undefined,
    },
    null,
    DEFAULT_SPEND_BASIS,
  );
  expect(lines.series[0]).not.toHaveProperty("overall");
});

test("a cost answer's amounts split by billing kind", () => {
  const response: MetricResponseOutput = {
    ...buckets([]),
    bucket: null,
    dimensions: ["billing_kind"],
    values: [
      {
        name: "cost_estimated",
        description: "",
        unit: "nano_usd",
        empty_bucket: "zero",
        is_additive: true,
      },
    ],
    series: [
      { dimensions: ["metered"], points: [{ start: FROM, samples: 1, values: [2e9] }] },
      { dimensions: ["included"], points: [{ start: FROM, samples: 1, values: [3e9] }] },
    ],
  };
  expect(costAmounts(response)).toEqual({ metered: 2, overflow: 0, included: 3, unknown: 0 });
});

test.each([
  { costs: [1e9, 2e9], unpriced: [0, 0], expected: 3 },
  { costs: [1e9, 0], unpriced: [0, 1], expected: 1 },
  { costs: [0, 0], unpriced: [0, 1], expected: 0 },
  { costs: [0, 0], unpriced: [1, 1], expected: null },
])(
  "shared-cost detail totals combine disjoint billing groups and retain unknown price: $costs/$unpriced",
  ({ costs, unpriced, expected }) => {
    function total(amounts: readonly number[], missing: readonly number[]): MetricResponseOutput {
      return {
        metric: "tools.shell_context_cost",
        from: FROM,
        to: "2026-11-02T00:00:00Z",
        bucket: null,
        dimensions: ["billing_kind"],
        values: [
          {
            name: "cost_estimated",
            description: "",
            unit: "nano_usd",
            empty_bucket: "zero",
            is_additive: false,
          },
          {
            name: "unpriced_call_count",
            description: "",
            unit: "count",
            empty_bucket: "zero",
            is_additive: false,
          },
          {
            name: "measured_call_count",
            description: "",
            unit: "count",
            empty_bucket: "zero",
            is_additive: false,
          },
        ],
        series: ["included", "metered"].map((kind, index) => ({
          dimensions: [kind],
          points: [
            {
              start: FROM,
              samples: 1,
              values: [amounts[index] ?? null, missing[index] ?? null, 1],
            },
          ],
        })),
        next_page_token: null,
      };
    }
    const read = (response: MetricResponseOutput): FigureSourceReads["total"] => ({
      status: "success",
      data: { data: response, status: 200, headers: new Headers() },
    });
    const current = read(total(costs, unpriced));
    const previous = read(total([4e9, 5e9], [0, 0]));
    const pending: FigureSourceReads["buckets"] = { status: "pending", data: undefined };
    const figure = toolFigureOf(
      "cost",
      { total: current, previousTotal: previous, buckets: pending, previousBuckets: pending },
      {
        isCompared: true,
        scope: scopeOf({ kind: "shell", name: "git" }),
        whole: undefined,
        basis: DEFAULT_SPEND_BASIS,
      },
    );
    if (expected === null) expect(figure.status).toBe("uncovered");
    else expect(figure).toMatchObject({ status: "measured", value: expected, previous: 9 });
  },
);

test.each([
  { basis: "total", value: 7, previous: 9, moneyKind: "total" },
  { basis: "spent", value: 2, previous: 0, moneyKind: "spent" },
  { basis: "plan_value", value: 5, previous: 9, moneyKind: "plan_value" },
] as const)(
  "the cost tile under $basis reads the money its basis counts, with its prefix",
  ({ basis, value, previous, moneyKind }) => {
    const total = (amounts: { included: number; metered: number }): FigureSourceReads["total"] => {
      const response = buckets(
        [
          { harness: "claude-code", billingKind: "included", values: [amounts.included] },
          { harness: "claude-code", billingKind: "metered", values: [amounts.metered] },
        ],
        "cost_estimated",
      );
      return {
        status: "success",
        data: { data: { ...response, bucket: null }, status: 200, headers: new Headers() },
      };
    };
    const pending: FigureSourceReads["buckets"] = { status: "pending", data: undefined };
    const figure = toolFigureOf(
      "cost",
      {
        total: total({ included: 5, metered: 2 }),
        previousTotal: total({ included: 9, metered: 0 }),
        buckets: pending,
        previousBuckets: pending,
      },
      { isCompared: true, scope: SCOPE, whole: undefined, basis },
    );
    expect(figure).toMatchObject({ status: "measured", value, previous, moneyKind });
  },
);

test("a tool's permission waits note ends in a period, as the Tools page's does", () => {
  const total: MetricResponseOutput = {
    ...buckets([{ harness: "claude-code", values: [4] }], "wait_count"),
    bucket: null,
  };
  const waitMs = {
    ...total,
    values: [
      ...total.values,
      {
        name: "wait_ms",
        description: "",
        unit: "milliseconds",
        empty_bucket: "zero",
        is_additive: true,
      },
    ],
    series: total.series.map((series) => ({
      ...series,
      points: series.points.map((point) => ({ ...point, values: [...point.values, 185_000] })),
    })),
  } satisfies MetricResponseOutput;
  const reads = {
    total: { status: "success", data: { data: waitMs, status: 200, headers: new Headers() } },
    previousTotal: { status: "pending", data: undefined },
    buckets: { status: "pending", data: undefined },
    previousBuckets: { status: "pending", data: undefined },
  } as const satisfies FigureSourceReads;
  expect(
    toolFigureOf("waits", reads, {
      isCompared: false,
      scope: SCOPE,
      whole: undefined,
      basis: DEFAULT_SPEND_BASIS,
    }).info,
  ).toBe("Calls waited 3 m 05 s in all for a permission decision.");
});
