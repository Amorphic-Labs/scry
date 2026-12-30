import { cleanup, render } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { Delta } from "./delta";

afterEach(cleanup);

test("a table cell's delta reads the percent change, red and named worse only when it moves the bad way", () => {
  const { container, rerender } = render(
    <Delta value={120} previous={100} unit="usd" worse="up" form="percent" />,
  );
  expect(container.textContent).toBe("▲up 20.0%, worse");
  expect(container.firstElementChild?.className).toContain("text-critical");

  rerender(<Delta value={80} previous={100} unit="usd" worse="up" form="percent" />);
  expect(container.textContent).toBe("▼down 20.0%");
  expect(container.firstElementChild?.className).not.toContain("text-critical");
});

test("a value new in this period, with nothing before it, reads new rather than a blank", () => {
  const { container, rerender } = render(
    <Delta value={12} previous={0} unit="usd" worse="up" form="percent" />,
  );
  expect(container.textContent).toBe("new");

  // A page that knows scry holds nothing earlier says so instead.
  rerender(
    <Delta
      value={12}
      previous={0}
      unit="usd"
      worse="up"
      form="change"
      newLabel="no data before Oct 13"
    />,
  );
  expect(container.textContent).toBe("no data before Oct 13");
  // Longer than its column on a phone, so it wraps between words where its row doesn't.
  expect(container.firstElementChild?.className).toContain("whitespace-normal");

  // A page that knows scry held earlier data shows the change's amount, as its percent has no value.
  for (const form of ["percent", "change"] as const) {
    rerender(<Delta value={12} previous={0} unit="usd" worse="up" form={form} newLabel={null} />);
    expect(container.textContent).toBe("+up $12.00, worse");
  }

  rerender(<Delta value={0} previous={0} unit="usd" worse="up" form="percent" />);
  expect(container.innerHTML).toBe("");
});

test("the change form leads with the change in its unit, red when bad, then the percent", () => {
  const { container, rerender } = render(
    <Delta value={167.05} previous={120.93} unit="usd" worse="up" form="change" />,
  );
  // The pause and the direction are for screen readers, which would hear "+$46.1238.1%".
  expect(container.textContent).toBe("+$46.12, up 38.1%, worse");
  expect(container.firstElementChild?.className).toContain("text-critical");

  rerender(<Delta value={80} previous={100} unit="usd" worse="up" form="change" />);
  expect(container.textContent).toBe("−$20.00, down 20.0%");
  expect(container.firstElementChild?.className).not.toContain("text-critical");

  rerender(<Delta value={15_000} previous={10_000} unit="count" worse={null} form="change" />);
  expect(container.textContent).toBe("+5,000, up 50.0%");

  // A percentage's change is already in points, so it shows once.
  rerender(<Delta value={91.5} previous={89} unit="percent" worse="down" form="change" />);
  expect(container.textContent).toBe("+up 2.5 pts");
});

test("a change that rounds to 0.0% reads as no change: no arrow, never red, but keeps its signed amount", () => {
  const cases = [
    { value: 100, previous: 100, form: "percent", text: "no change 0.0%" },
    { value: 1000.4, previous: 1000, form: "percent", text: "no change 0.0%" },
    { value: 999.6, previous: 1000, form: "percent", text: "no change 0.0%" },
    { value: 100, previous: 100, form: "change", text: "$0.00, no change 0.0%" },
    { value: 1000.4, previous: 1000, form: "change", text: "+$0.40, no change 0.0%" },
    { value: 10_004, previous: 10_000, form: "change", text: "+$4.00, no change 0.0%" },
    // The same size each way reads apart by its sign alone.
    { value: 1_000_400, previous: 1_000_000, form: "change", text: "+$400.00, no change 0.0%" },
    { value: 999_600, previous: 1_000_000, form: "change", text: "−$400.00, no change 0.0%" },
    { value: 1000.001, previous: 1000, form: "change", text: "+<$0.01, no change 0.0%" },
    { value: 1000.6, previous: 1000, form: "percent", text: "▲up 0.1%, worse" },
    { value: 1000.6, previous: 1000, form: "change", text: "+$0.60, up 0.1%, worse" },
  ] as const;
  const { container, rerender } = render(
    <Delta value={0} previous={1} unit="usd" worse="up" form="percent" />,
  );
  for (const { value, previous, form, text } of cases) {
    rerender(<Delta value={value} previous={previous} unit="usd" worse="up" form={form} />);
    expect(container.textContent, `${value} against ${previous}`).toBe(text);
    expect(container.firstElementChild?.className.includes("text-critical")).toBe(
      text.endsWith("worse"),
    );
  }
});

test("the absolute form shows the signed amount alone, red and named worse only when it moves the bad way", () => {
  const { container, rerender } = render(
    <Delta value={1320} previous={1200} unit="ms" worse="up" form="absolute" />,
  );
  // The sign is for the eye; screen readers hear the direction in words, as in every form.
  expect(container.textContent).toBe("+up 120 ms, worse");
  expect(container.firstElementChild?.className).toContain("text-critical");

  rerender(<Delta value={1080} previous={1200} unit="ms" worse="up" form="absolute" />);
  expect(container.textContent).toBe("−down 120 ms");
  expect(container.firstElementChild?.className).not.toContain("text-critical");

  rerender(
    <Delta value={42.7} previous={42.3} unit="tokens-per-second" worse="down" form="absolute" />,
  );
  expect(container.textContent).toBe("+up 0.4 tok/s");

  rerender(<Delta value={1.08} previous={1.05} unit="multiple" worse="up" form="absolute" />);
  expect(container.textContent).toBe("+up 0.03, worse");
});

test("a percentage moves by its signed points in every form", () => {
  const { container, rerender } = render(
    <Delta value={88.4} previous={89.7} unit="percent" worse="down" form="absolute" />,
  );
  for (const form of ["absolute", "change", "percent"] as const) {
    rerender(<Delta value={88.4} previous={89.7} unit="percent" worse="down" form={form} />);
    expect(container.textContent, form).toBe("−down 1.3 pts, worse");
    expect(container.firstElementChild?.className, form).toContain("text-critical");
  }
});

test("an absolute change that shows as zero reads as no change: no sign, never red", () => {
  const { container, rerender } = render(
    <Delta value={1200.4} previous={1200} unit="ms" worse="up" form="absolute" />,
  );
  expect(container.textContent).toBe("no change 0 ms");
  expect(container.firstElementChild?.className).not.toContain("text-critical");

  rerender(<Delta value={89.74} previous={89.7} unit="percent" worse="down" form="absolute" />);
  expect(container.textContent).toBe("no change 0.0 pts");
});

test("an absolute change from nothing is its amount, since only a percent needs a base", () => {
  const { container } = render(
    <Delta value={340} previous={0} unit="ms" worse="up" form="absolute" />,
  );
  expect(container.textContent).toBe("+up 340 ms, worse");
});

test("a change that isn't finite renders nothing in every form and unit", () => {
  const cases = [
    { value: Number.NaN, previous: 1200, unit: "ms" },
    { value: 1200, previous: Number.POSITIVE_INFINITY, unit: "ms" },
    { value: Number.POSITIVE_INFINITY, previous: 12, unit: "usd" },
    { value: Number.NEGATIVE_INFINITY, previous: 12, unit: "count" },
    { value: 1.08, previous: Number.NaN, unit: "multiple" },
    { value: Number.NaN, previous: 42.3, unit: "tokens-per-second" },
    { value: Number.NaN, previous: 89.7, unit: "percent" },
  ] as const;
  const { container, rerender } = render(
    <Delta value={1} previous={1} unit="ms" worse="up" form="absolute" />,
  );
  for (const { value, previous, unit } of cases) {
    for (const form of ["absolute", "change", "percent"] as const) {
      rerender(<Delta value={value} previous={previous} unit={unit} worse="up" form={form} />);
      expect(container.innerHTML, `${value} against ${previous} in ${unit}, ${form}`).toBe("");
    }
  }
});

test("a stale value keeps its change, in grey, even when it moves the bad way", () => {
  const { container } = render(
    <Delta value={120} previous={100} unit="usd" worse="up" isStale form="percent" />,
  );
  expect(container.textContent).toBe("▲up 20.0%");
  expect(container.firstElementChild?.className).toContain("text-muted-foreground");
  expect(container.firstElementChild?.className).not.toContain("text-critical");
});

test("a move of one size reads the same size up and down at the rounding tie", () => {
  const { container, rerender } = render(
    <Delta value={1000.5} previous={1000} unit="usd" worse={null} form="percent" />,
  );
  expect(container.textContent).toBe("▲up 0.1%");

  rerender(<Delta value={999.5} previous={1000} unit="usd" worse={null} form="percent" />);
  expect(container.textContent).toBe("▼down 0.1%");
});
