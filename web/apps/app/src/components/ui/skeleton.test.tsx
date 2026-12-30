import { cleanup, render } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { InlineSkeleton, Skeleton } from "./skeleton";

afterEach(cleanup);

test("an inline skeleton is a span, so it can stand in a paragraph", () => {
  const { container } = render(
    <p>
      Spend <InlineSkeleton className="h-3 w-44" />
    </p>,
  );

  const skeleton = container.querySelector("p > span[data-slot=skeleton]");
  expect(skeleton).not.toBeNull();
  expect(skeleton?.className).toContain("animate-pulse");
});

test("a skeleton sets its width variable only when given a width", () => {
  const { container } = render(
    <>
      <Skeleton className="h-3 w-12" />
      <Skeleton className="h-3" width="2/5" />
    </>,
  );

  const [unsized, sized] = container.querySelectorAll<HTMLElement>("[data-slot=skeleton]");
  expect(unsized?.getAttribute("style")).toBeNull();
  expect(sized?.style.getPropertyValue("--skeleton-width")).toBe("calc(2/5 * 100%)");
});
