import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { hierarchy, partition } from "d3-hierarchy";
import { afterEach, describe, expect, test, vi } from "vite-plus/test";
import { ZoomSunburst, legendRows } from "./zoom-sunburst";
import type { MapNode } from "./zoom-treemap";

/** A kind with `tools` tools, the first largest, each with one outcome so it has parts. */
function kind(id: string, tools: number, calls: number): MapNode {
  return {
    id,
    label: id,
    value: 0,
    children: Array.from({ length: tools }, (_, index) => ({
      id: `${id}:${String(index)}`,
      label: `${id} ${String(index)}`,
      value: 0,
      children: [{ id: `o:${id}:${String(index)}`, label: "Succeeded", value: calls - index }],
    })),
  };
}

/** The inner ring of `kinds` as the sunburst lays it out, largest first. */
function ringOf(kinds: MapNode[]) {
  const tree = hierarchy<MapNode>({ id: "all", label: "Every call", value: 0, children: kinds })
    .sum((node) => (node.children === undefined ? node.value : 0))
    // oxlint-disable-next-line unicorn/no-array-sort -- d3-hierarchy's in-place Node#sort, not Array#sort
    .sort((a, b) => (b.value ?? 0) - (a.value ?? 0));
  return partition<MapNode>()(tree).children ?? [];
}

/** Each row as its label, a "+N more" row as "+N". */
const labels = (rows: ReturnType<typeof legendRows>) =>
  rows.map((row) => (row.kind === "more" ? `+${String(row.hidden.length)}` : row.node.data.label));

describe("legendRows", () => {
  // A busy install's range: 25 built-in tools, 42 MCP tools, 2 subagent types and 1 skill.
  const ring = ringOf([
    kind("builtin", 25, 2000),
    kind("mcp", 42, 120),
    kind("subagent", 2, 160),
    kind("skill", 1, 66),
  ]);

  test("fits the budget, every kind naming its largest tool before any names a second", () => {
    expect(labels(legendRows(ring, 12))).toEqual([
      "builtin",
      "builtin 0",
      "builtin 1",
      "+23",
      "mcp",
      "mcp 0",
      "+41",
      "subagent",
      "subagent 0",
      "subagent 1",
      "skill",
      "skill 0",
    ]);
  });

  test("no kind names a second tool while another kind names none", () => {
    // Five kinds of three tools: the four rows left after the kinds name the first two kinds'
    // largest tools, each with its "+N more", so the third kind's second never comes before the
    // fourth kind's first.
    const five = ringOf(
      ["a", "b", "c", "d", "e"].map((id, index) => kind(id, 3, 500 - index * 50)),
    );
    expect(labels(legendRows(five, 12))).toEqual([
      "a",
      "a 0",
      "+2",
      "b",
      "b 0",
      "+2",
      "c",
      "c 0",
      "+2",
      "d",
      "e",
    ]);
  });

  test("without a budget, lists every tool and no more row", () => {
    const rows = legendRows(ring, Number.POSITIVE_INFINITY);
    expect(rows).toHaveLength(4 + 25 + 42 + 2 + 1);
    expect(rows.some((row) => row.kind === "more")).toBe(false);
  });

  test("past the budget in arcs alone, the rest of the ring goes behind one more row", () => {
    const wide = ringOf(
      Array.from({ length: 25 }, (_, index) => ({
        id: `t${String(index)}`,
        label: `t${String(index)}`,
        value: 100 - index,
      })),
    );
    const rows = legendRows(wide, 12);
    expect(rows).toHaveLength(12);
    expect(labels(rows).at(-1)).toBe("+14");
  });
});

describe("ZoomSunburst", () => {
  afterEach(cleanup);

  const root: MapNode = {
    id: "all",
    label: "Every call",
    value: 0,
    children: [kind("builtin", 25, 2000), kind("mcp", 3, 100)],
  };
  const props = {
    root,
    path: [],
    onZoom: () => undefined,
    format: String,
    measure: "calls",
    size: 300,
    fill: () => "grey",
    legendHeading: "Kind and tool",
    figureKey: null,
  };

  test("with a row limit, a +N more row opens every row instead of growing the legend", () => {
    const onShowAll = vi.fn();
    render(<ZoomSunburst {...props} rowLimit={{ rows: 6, onShowAll }} />);
    expect(screen.getAllByRole("row")).toHaveLength(1 + 6);
    fireEvent.click(screen.getByRole("button", { name: "Show 24 more under builtin" }));
    expect(onShowAll).toHaveBeenCalledOnce();
    expect(screen.getAllByRole("row")).toHaveLength(1 + 6);
  });

  test("without a row limit, the legend lists every row", () => {
    render(<ZoomSunburst {...props} />);
    expect(screen.getAllByRole("row")).toHaveLength(1 + 2 + 25 + 3);
    expect(screen.queryByRole("button", { name: /^Show \d+ more/u })).toBeNull();
  });
});
