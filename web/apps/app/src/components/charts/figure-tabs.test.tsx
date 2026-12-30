import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import type { ComponentProps, ReactNode } from "react";
import { afterEach, expect, test } from "vite-plus/test";
import { FigureNumber } from "./figure-number";
import { FigureTabs } from "./figure-tabs";
import { tileWidthMin } from "./metric-tile";
import type { Figure } from "./figure-tabs";

afterEach(cleanup);

const TREND = {
  series: [{ id: "all", values: [1, 2, 3] }],
  colorBy: "neutral",
  shape: "line",
} as const;

const FIGURES: readonly Figure[] = [
  {
    id: "spend",
    status: "measured",
    gaps: [],
    label: "Spend",
    value: 341.71,
    unit: "usd",
    previous: 300,
    worse: "up",
    changeForm: "percent",
    trend: TREND,
    note: "62% API",
  },
  {
    id: "calls",
    status: "measured",
    gaps: [],
    label: "Calls",
    value: 3026,
    unit: "count",
    previous: 2700,
    worse: null,
    changeForm: "percent",
    trend: TREND,
  },
  {
    id: "hit",
    status: "measured",
    gaps: [],
    label: "Cache hit",
    value: 88.4,
    unit: "percent",
    previous: 89.7,
    worse: "down",
    changeForm: "absolute",
    trend: TREND,
  },
];

function Tabs({
  previous,
  figures: given = FIGURES,
  error,
  header,
  renderHeader,
}: {
  previous?: number | null;
  figures?: readonly Figure[];
  error?: ComponentProps<typeof FigureTabs>["error"];
  header?: ReactNode;
  renderHeader?: (figureMenu: ReactNode) => ReactNode;
}) {
  const [selectedId, setSelectedId] = useState("spend");
  const figures = given.map((figure) =>
    previous === undefined || figure.status !== "measured" ? figure : { ...figure, previous },
  );
  return (
    <FigureTabs
      label="Usage figures"
      figures={figures}
      selectedId={selectedId}
      onSelect={setSelectedId}
      {...(renderHeader === undefined ? { header } : { renderHeader })}
      {...(error === undefined ? {} : { error })}
    >
      <p>Chart of {selectedId}</p>
    </FigureTabs>
  );
}

test("the header's figure menu selects the same chart and tab", async () => {
  render(<Tabs header={<span>Context</span>} />);
  fireEvent.click(screen.getByRole("button", { name: "Spend" }));
  fireEvent.click(await screen.findByRole("menuitemradio", { name: "Calls" }));
  expect(screen.getByText("Chart of calls")).toBeTruthy();
  expect(screen.getByRole("tab", { name: /^Calls/u }).getAttribute("aria-selected")).toBe("true");
});

test("a rendered header places the figure menu among its own tokens, or leaves it out", () => {
  const { unmount } = render(
    <Tabs
      renderHeader={(figureMenu) => (
        <p>
          {figureMenu}
          <span>by harness</span>
        </p>
      )}
    />,
  );
  expect(screen.getByText("by harness").parentElement?.textContent).toBe("Spendby harness");
  unmount();

  render(<Tabs renderHeader={() => <span>Duration</span>} />);
  expect(screen.queryByRole("button", { name: "Spend" })).toBeNull();
});

/** The first button of the name: a figure's info icon repeats its label. */
function firstButton(name: string): HTMLElement {
  const [button] = screen.getAllByRole("button", { name });
  if (button === undefined) throw new Error(`no button named ${name}`);
  return button;
}

function selectedTab() {
  return screen.getAllByRole("tab").find((tab) => tab.getAttribute("aria-selected") === "true");
}

test("a click selects a figure and shows its chart", () => {
  render(<Tabs />);

  fireEvent.click(screen.getByRole("tab", { name: /Calls/ }));

  expect(selectedTab()?.textContent).toContain("Calls");
  expect(screen.getByRole("tabpanel", { name: "Calls" }).textContent).toBe("Chart of calls");
});

test("arrow keys, Home and End move the selection and the focus, wrapping at the ends", () => {
  render(<Tabs />);
  const spend = screen.getByRole("tab", { name: /Spend/ });

  fireEvent.keyDown(spend, { key: "ArrowRight" });
  expect(selectedTab()?.textContent).toContain("Calls");
  expect(document.activeElement).toBe(selectedTab());

  fireEvent.keyDown(document.activeElement ?? spend, { key: "End" });
  expect(selectedTab()?.textContent).toContain("Cache hit");
  fireEvent.keyDown(document.activeElement ?? spend, { key: "ArrowRight" });
  expect(selectedTab()?.textContent).toContain("Spend");
  fireEvent.keyDown(document.activeElement ?? spend, { key: "ArrowLeft" });
  expect(selectedTab()?.textContent).toContain("Cache hit");
  fireEvent.keyDown(document.activeElement ?? spend, { key: "Home" });
  expect(selectedTab()?.textContent).toContain("Spend");
  // Only the selected tab is in the tab order.
  expect(screen.getAllByRole("tab").map((tab) => tab.tabIndex)).toEqual([0, -1, -1]);
});

test("a delta is red only when it moves the way the figure calls bad", () => {
  render(<Tabs />);
  // The delta is the element whose text runs from its arrow or sign to its number.
  const delta = (name: RegExp) =>
    within(screen.getByRole("tab", { name })).getByText(
      (_, element) => element?.tagName === "SPAN" && /^[▲▼+−].*\d/u.test(element.textContent),
    );

  // Spend rose and rising is bad; calls rose and neither way is bad; the hit rate fell, which is bad.
  expect(delta(/Spend/).textContent).toBe("▲up 13.9%, worse");
  expect(delta(/Spend/).className).toContain("text-critical");
  expect(delta(/Calls/).textContent).toBe("▲up 12.1%");
  expect(delta(/Calls/).className).not.toContain("text-critical");
  // A hit rate is a ratio, so it moves by its signed points.
  expect(delta(/Cache hit/).textContent).toBe("−down 1.3 pts, worse");
  expect(delta(/Cache hit/).className).toContain("text-critical");
});

test("each figure reads its change in its own form: a percent or an amount in its unit", () => {
  const latency: Figure = {
    id: "p95",
    status: "measured",
    gaps: [],
    label: "p95",
    value: 1320,
    unit: "ms",
    previous: 1200,
    worse: "up",
    changeForm: "absolute",
    trend: TREND,
  };
  const [spend] = FIGURES;
  if (spend === undefined) throw new Error("spend fixture exists");
  render(<Tabs figures={[spend, latency]} />);

  expect(screen.getByRole("tab", { name: /Spend/ }).textContent).toContain("$341.71▲up 13.9%");
  expect(screen.getByRole("tab", { name: /p95/ }).textContent).toContain("1.32 s+up 120 ms, worse");
});

test("a figure in the change form reads its amount, then its percent", () => {
  const [spend] = FIGURES;
  if (spend?.status !== "measured") throw new Error("spend fixture is measured");
  render(<Tabs figures={[{ ...spend, changeForm: "change" }]} />);

  const tab = screen.getByRole("tab", { name: /Spend/ });
  expect(tab.textContent).toContain("$341.71+$41.71, up 13.9%, worse");
  const percent = tab.querySelector("[data-slot=delta-percent]");
  expect(percent?.textContent).toBe("up 13.9%, worse");
});

test("no delta shows when nothing is compared", () => {
  render(<Tabs previous={null} />);

  expect(screen.getByRole("tab", { name: /Spend/ }).textContent).toBe("Spend$341.7162% API");
});

test("a figure's note follows its value, or its label when a change takes the value's line", () => {
  const { unmount } = render(<Tabs previous={null} />);
  const note = () => within(screen.getByRole("tab", { name: /Spend/ })).getByText("62% API");
  expect(note().parentElement?.textContent).toBe("$341.7162% API");
  expect(note().getAttribute("title")).toBe("62% API");
  unmount();

  render(<Tabs />);
  expect(note().parentElement?.textContent).toBe("Spend62% API");
});

test("a figure's info button sits outside its tab and opens on a click", () => {
  const [spend, ...rest] = FIGURES;
  if (spend?.status !== "measured") throw new Error("spend fixture is measured");
  render(<Tabs figures={[{ ...spend, info: "Spend is estimated at API prices." }, ...rest]} />);

  const tab = screen.getByRole("tab", { name: /Spend/ });
  const info = screen.getByRole("button", { name: "About Spend" });
  // The tab list holds only tabs, so the button is neither in a tab nor in the list.
  expect(tab.contains(info)).toBe(false);
  expect(screen.getByRole("tablist").contains(info)).toBe(false);
  expect(tab.textContent).toBe("Spend62% API$341.71▲up 13.9%, worse");

  fireEvent.click(info);
  expect(screen.getByText("Spend is estimated at API prices.")).toBeDefined();
});

test("every figure carries its own info button, which opens without changing the selection", () => {
  const figures = FIGURES.map((figure) => ({ ...figure, info: `What ${figure.label} means` }));
  render(<Tabs figures={figures} />);

  const buttons = screen.getAllByRole("button", { name: /^About / });
  expect(buttons.map((button) => button.getAttribute("aria-label"))).toEqual([
    "About Spend",
    "About Calls",
    "About Cache hit",
  ]);
  // Only the selected figure's button is a Tab stop; the rest are reached by pointer or tap.
  expect(buttons.map((button) => button.tabIndex)).toEqual([0, -1, -1]);

  fireEvent.click(screen.getByRole("button", { name: "About Calls" }));
  expect(screen.getByText("What Calls means")).toBeDefined();
  expect(selectedTab()?.textContent).toContain("Spend");

  fireEvent.click(screen.getByRole("tab", { name: /Calls/ }));
  expect(
    screen.getAllByRole("button", { name: /^About / }).map((button) => button.tabIndex),
  ).toEqual([-1, 0, -1]);
});

test("a figure with neither info nor a gap has no info button", () => {
  render(<Tabs />);

  expect(screen.queryByRole("button", { name: /^About / })).toBeNull();
});

test("a loading figure reserves note space only when its loaded figure will carry one", () => {
  render(
    <Tabs
      figures={[
        { id: "spend", label: "Spend", unit: "usd", status: "pending", hasNote: true },
        { id: "calls", label: "Calls", unit: "count", status: "pending" },
      ]}
    />,
  );

  // The value and the trend, and the note's place in the label row only for Spend.
  const skeletons = (name: RegExp) =>
    screen.getByRole("tab", { name }).querySelectorAll("[data-slot=skeleton]").length;
  expect([skeletons(/Spend/), skeletons(/Calls/)]).toEqual([3, 2]);
});

test("a figure without a note draws no note line", () => {
  render(<Tabs />);

  const noteLine = (name: RegExp) =>
    screen.getByRole("tab", { name }).querySelector("[data-slot=figure-note]");
  expect(noteLine(/Spend/)?.textContent).toBe("62% API");
  expect(noteLine(/Calls/)).toBeNull();
});

test("spend past $10,000 reads compact in the figure", () => {
  const [spend, ...rest] = FIGURES;
  if (spend?.status !== "measured") throw new Error("spend fixture is measured");
  render(<Tabs figures={[{ ...spend, value: 1_284_903.17, previous: null }, ...rest]} />);

  expect(screen.getByRole("tab", { name: /Spend/ }).textContent).toContain("$1.28M");
});

test("a loading figure shows its label, an uncovered one a dash and its gap", () => {
  render(
    <Tabs
      figures={[
        { id: "spend", label: "Spend", unit: "usd", status: "pending" },
        {
          id: "hit",
          label: "Cache hit",
          unit: "percent",
          status: "uncovered",
          gap: "OTel off: no cache reads reported",
        },
      ]}
    />,
  );

  expect(screen.getByRole("tab", { name: /Spend/ }).textContent).toBe("Spend");
  expect(screen.getByRole("tablist").getAttribute("aria-busy")).toBe("true");
  const uncovered = screen.getByRole("tab", { name: /Cache hit/ });
  expect(uncovered.textContent).toBe("Cache hit–OTel off: no cache reads reported");
  // The gap shows under the dash, so the dash repeats it nowhere.
  expect(uncovered.querySelector("[data-slot=tooltip-trigger]")).toBeNull();
});

test("a figure missing a source for part of the range is marked and its warning names the gap", () => {
  const gap = "No Codex data from Oct 30, 08:00 to Nov 1, 12:00";
  render(<Tabs figures={FIGURES.map((figure) => ({ ...figure, gaps: [{ reason: gap }] }))} />);

  // The tab's name carries the gap for a screen reader; the warning icon is the tile's mark.
  const spend = screen.getByRole("tab", {
    name: (name) => name.startsWith("Spend") && name.includes(gap),
  });
  expect(spend.querySelector("[class*=lucide-info]")).toBeNull();
  // The gap is words in the hover card, drawn once the icon is opened, never a line of the panel.
  expect(screen.queryAllByText(gap, { selector: "p" })).toHaveLength(0);
  fireEvent.click(firstButton(gap));
  expect(screen.getAllByText(gap, { selector: "p" })).toHaveLength(1);
});

test("a gap with a retry draws it beside the gap's reason", () => {
  const gap = "Coverage couldn't load: the server answered 503";
  let retries = 0;
  const [spend, ...rest] = FIGURES;
  if (spend?.status !== "measured") throw new Error("spend fixture is measured");
  render(
    <Tabs
      figures={[
        { ...spend, gaps: [{ reason: gap, onRetry: () => (retries += 1) }] },
        ...rest.map((figure) => ({ ...figure, gaps: [{ reason: gap }] })),
      ]}
    />,
  );

  fireEvent.click(firstButton(gap));
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));

  expect(screen.getByRole("button", { name: "Retry" }).parentElement?.textContent).toContain(gap);
  expect(retries).toBe(1);
});

test("a retry sits beside the warning of a figure whose source it fetches again", () => {
  const unpriced = "3 calls unpriced";
  const coverage = "Coverage couldn't load: the server answered 503";
  const [spend, ...rest] = FIGURES;
  if (spend?.status !== "measured") throw new Error("spend fixture is measured");
  render(
    <Tabs
      figures={[
        { ...spend, gaps: [{ reason: unpriced }, { reason: coverage, onRetry: () => undefined }] },
        ...rest,
      ]}
    />,
  );

  // One warning holds both reasons, so its one Retry follows them both.
  const both = `${unpriced} ${coverage}`;
  fireEvent.click(screen.getByRole("button", { name: both }));
  expect(screen.getByRole("button", { name: "Retry" }).parentElement?.textContent).toBe(
    `${both}Retry`,
  );
  expect(within(screen.getByText(both, { selector: "p" })).queryByRole("button")).toBeNull();
});

test("after a failed refresh the figures keep their values and changes, the time named once", () => {
  render(
    <Tabs
      error={{
        message: "Cannot refresh: the server answered 503.",
        lastGoodTime: "12:04",
        onRetry: () => undefined,
      }}
    />,
  );

  expect(screen.getByRole("alert").textContent).toContain("from 12:04");
  const spend = screen.getByRole("tab", { name: /Spend/ });
  expect(spend.textContent).toContain("$341.71▲up");
  expect(spend.textContent).not.toContain("as of");
  // The change is stale too, so it stays grey even though spend went up.
  expect(
    within(spend).getByText(/up/u, { selector: "span" }).parentElement?.className,
  ).not.toContain("text-critical");
});

test("a figure sets its unit runs, a leading $ included, apart from its digits and sign", () => {
  const { container, rerender } = render(<FigureNumber text="$15.2K" isStale={false} />);
  const units = () => [...container.querySelectorAll("span span")].map((unit) => unit.textContent);
  expect(container.textContent).toBe("$15.2K");
  expect(units()).toEqual(["$", "K"]);
  rerender(<FigureNumber text="-1.5 h" isStale={false} />);
  expect(container.textContent).toBe("-1.5 h");
  expect(units()).toEqual([" h"]);
});

test("a phone-narrow row's tile floor lets two tiles sit across", () => {
  expect(Math.floor(390 / tileWidthMin(390))).toBe(2);
  expect(tileWidthMin(1000)).toBe(256);
});
