import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { FacetRail } from "./facet-rail";
import type { FacetGroup } from "./facet-rail";

afterEach(cleanup);

// The model shades the chart theme reads, set before the first render reads and caches it.
document.documentElement.style.setProperty("--model-opus", "#c95a37");
document.documentElement.style.setProperty("--model-sonnet", "#e29e47");

const HARNESS: FacetGroup = {
  id: "harness",
  label: "Harness",
  values: [
    { id: "claude-code", label: "Claude Code", count: 6, isSelected: false, tone: "claude-code" },
    { id: "codex", label: "Codex", count: 2, isSelected: true, tone: "codex" },
    { id: "other", label: "Other", count: 0, isSelected: false },
  ],
};

test("each value shows its count and its share of the group, and a zero value no share", () => {
  render(<FacetRail groups={[HARNESS]} onToggle={vi.fn()} onClear={vi.fn()} />);

  const shares = screen.getAllByText(/%$/).map((share) => share.textContent);
  expect(shares).toEqual(["75%", "25%"]);
  expect(screen.getByRole("checkbox", { name: "Other" }).closest("label")?.textContent).toBe(
    "Other0",
  );
});

test("counts read in the kit's count format, and a share too small to round to 1% reads <1%", () => {
  const model: FacetGroup = {
    id: "model",
    label: "Model",
    values: [
      { id: "opus", label: "claude-opus-4", count: 12_345, isSelected: false },
      { id: "sonnet", label: "claude-sonnet-4-5", count: 3021, isSelected: false },
      { id: "haiku", label: "claude-haiku-4-5", count: 60, isSelected: false },
    ],
  };
  render(<FacetRail groups={[model]} onToggle={vi.fn()} onClear={vi.fn()} />);

  const row = (name: string) =>
    screen.getByRole("checkbox", { name }).closest("label")?.textContent;
  expect(row("claude-opus-4")).toBe("claude-opus-412.3K80%");
  expect(row("claude-sonnet-4-5")).toBe("claude-sonnet-4-53,02120%");
  expect(row("claude-haiku-4-5")).toBe("claude-haiku-4-560<1%");
});

test("facets key each value by a rounded square, with a harness's logo after it", () => {
  const model: FacetGroup = {
    id: "model",
    label: "Model",
    values: [
      {
        id: "gemini-helium-high",
        label: "Gemini Helium High",
        count: 1,
        isSelected: false,
        tone: "model",
      },
    ],
  };
  render(<FacetRail groups={[HARNESS, model]} onToggle={vi.fn()} onClear={vi.fn()} />);
  const row = (name: string) => screen.getByRole("checkbox", { name }).closest("label");
  expect(row("Claude Code")?.querySelector("svg[data-logo]")).toBeTruthy();
  for (const name of ["Claude Code", "Other", "Gemini Helium High"]) {
    expect(row(name)?.querySelector("svg > rect[rx]")).toBeTruthy();
  }
});

test("toggling a value and clearing a group report the group and value", () => {
  const onToggle = vi.fn<(groupId: string, valueId: string) => void>();
  const onClear = vi.fn<(groupId: string) => void>();
  render(<FacetRail groups={[HARNESS]} onToggle={onToggle} onClear={onClear} />);

  fireEvent.click(screen.getByRole("checkbox", { name: "Claude Code" }));
  fireEvent.click(screen.getByRole("button", { name: "Clear Harness" }));
  expect(onToggle).toHaveBeenCalledWith("harness", "claude-code");
  expect(onClear).toHaveBeenCalledWith("harness");
});

test("past six values, the rest fold behind Show all, except a selected one, which stays listed", () => {
  const project: FacetGroup = {
    id: "project",
    label: "Project",
    values: Array.from({ length: 9 }, (_, i) => ({
      id: `p${String(i)}`,
      label: `project-${String(i)}`,
      count: 20 - i,
      isSelected: i === 7,
    })),
  };
  render(<FacetRail groups={[project]} onToggle={vi.fn()} onClear={vi.fn()} />);

  const listed = () => screen.getAllByRole("checkbox").map((box) => box.getAttribute("aria-label"));
  expect(listed()).toEqual([
    "project-0",
    "project-1",
    "project-2",
    "project-3",
    "project-4",
    "project-5",
    "project-7",
  ]);
  fireEvent.click(screen.getByRole("button", { name: "Show all 9" }));
  expect(listed()).toHaveLength(9);
  fireEvent.click(screen.getByRole("button", { name: "Show fewer" }));
  expect(listed()).toHaveLength(7);
});

test("a facet whose values past six are all selected draws no Show all, since none would unfold", () => {
  const project: FacetGroup = {
    id: "project",
    label: "Project",
    values: Array.from({ length: 7 }, (_, i) => ({
      id: `p${String(i)}`,
      label: `project-${String(i)}`,
      count: 20 - i,
      isSelected: i === 6,
    })),
  };
  render(<FacetRail groups={[project]} onToggle={vi.fn()} onClear={vi.fn()} />);

  expect(screen.getAllByRole("checkbox")).toHaveLength(7);
  expect(screen.queryByRole("button", { name: /Show all/u })).toBeNull();
});

test("a model value wears its model's series color, in its swatch and its mix bar segment", () => {
  const model: FacetGroup = {
    id: "model",
    label: "Model",
    values: [
      { id: "claude-opus-4", label: "claude-opus-4", count: 3, isSelected: false, tone: "model" },
      {
        id: "claude-sonnet-4-5",
        label: "claude-sonnet-4-5",
        count: 1,
        isSelected: true,
        tone: "model",
      },
    ],
  };
  render(<FacetRail groups={[model]} onToggle={vi.fn()} onClear={vi.fn()} />);

  const swatch = (name: string) =>
    screen
      .getByRole("checkbox", { name })
      .closest("label")
      ?.querySelector("svg > rect")
      ?.getAttribute("fill");
  expect(swatch("claude-opus-4")).toBe("#c95a37");
  expect(swatch("claude-sonnet-4-5")).toBe("#e29e47");
  const segments = screen
    .getByRole("region", { name: "Model" })
    .querySelectorAll(":scope > svg > rect");
  expect([...segments].map((segment) => segment.getAttribute("fill"))).toEqual([
    "#c95a37",
    "#e29e47",
  ]);
});
