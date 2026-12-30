import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { Tabs, TabsList, TabsTrigger } from "./tabs";

afterEach(cleanup);

test("vertical tabs tell assistive technology their orientation", () => {
  render(
    <Tabs orientation="vertical" defaultValue="general">
      <TabsList>
        <TabsTrigger value="general">General</TabsTrigger>
        <TabsTrigger value="charts">Charts</TabsTrigger>
      </TabsList>
    </Tabs>,
  );

  expect(screen.getByRole("tablist").getAttribute("aria-orientation")).toBe("vertical");
});
