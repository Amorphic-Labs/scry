import { cleanup, render, screen } from "@testing-library/react";
import HourglassIcon from "lucide-react/icons/hourglass";
import { afterEach, expect, test } from "vite-plus/test";
import { Status } from "./status";

afterEach(cleanup);

test("a slow status wears the slow tag's gauge, a warning its triangle", () => {
  render(
    <>
      <Status level="slow" label="Slow" />
      <Status level="warning" label="Behind" />
    </>,
  );

  const icon = (label: string) =>
    screen.getByText(label).parentElement?.querySelector("svg")?.getAttribute("class");
  expect(icon("Slow")).toContain("gauge");
  expect(icon("Behind")).toContain("triangle-alert");
});

test("a status can name its state with its own icon in place of its level's", () => {
  render(<Status level="warning" label="Waiting" icon={HourglassIcon} />);

  const icon = screen.getByText("Waiting").parentElement?.querySelector("svg");
  expect(icon?.getAttribute("class")).toContain("hourglass");
  expect(icon?.getAttribute("class")).not.toContain("triangle-alert");
});
