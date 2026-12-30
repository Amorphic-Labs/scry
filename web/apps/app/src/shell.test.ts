import { expect, test } from "vite-plus/test";
import { destinations } from "#/lib/shortcuts";
import { features } from "#/shell";

test("the nav lists the built pages in order, each keeping its shortcut", () => {
  expect(destinations(features).map((page) => [page.label, page.hotkey?.join(" ")])).toEqual([
    ["Home", "G H"],
    ["Settings", "G S"],
    ["Sessions", "G E"],
    ["Usage", "G U"],
    ["Tools", "G T"],
    ["Latency", "G L"],
    ["Monitors", "G M"],
    ["Query", "G Y"],
    ["System health", "G P"],
  ]);
});
