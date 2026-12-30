import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { CappedList } from "./capped-list";

afterEach(cleanup);

const NUMBERS = Array.from({ length: 12 }, (_, index) => 141 - index);

function renderList(numbers: readonly number[]) {
  render(
    <CappedList
      items={numbers}
      limit={3}
      noun="pull requests"
      keyOf={String}
      renderItem={(number) => <a href={`https://example.com/pull/${String(number)}`}>#{number}</a>}
    />,
  );
}

test("three of twelve items show, then +9, which opens all twelve as links", () => {
  renderList(NUMBERS);

  expect(screen.getAllByRole("link").map((link) => link.textContent)).toEqual([
    "#141",
    "#140",
    "#139",
  ]);
  const more = screen.getByRole("button", { name: "Show all 12 pull requests" });
  expect(more.textContent).toBe("+9");

  fireEvent.click(more);
  const links = screen.getAllByRole("listitem").map((item) => item.querySelector("a"));
  expect(links.map((link) => link?.textContent)).toEqual(NUMBERS.map((number) => `#${number}`));
  expect(links[11]?.getAttribute("href")).toBe("https://example.com/pull/130");
});

test("a list at its limit has no button", () => {
  renderList(NUMBERS.slice(0, 3));

  expect(screen.getAllByRole("link")).toHaveLength(3);
  expect(screen.queryByRole("button")).toBeNull();
});
