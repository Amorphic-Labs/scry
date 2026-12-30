// @vitest-environment node
import HeartPulseIcon from "lucide-react/icons/heart-pulse";
import { expect, test } from "vite-plus/test";
import { PALETTE_HOTKEY, ariaKeyShortcuts, destinations } from "./shortcuts";

test("each page takes the first letter of its label that no earlier page took", () => {
  const pages = destinations([
    { id: "quota", nav: [{ label: "Quota", to: "/latency" }] },
    { id: "sessions", nav: [{ label: "Sessions", to: "/sessions" }] },
    { id: "usage", nav: [{ label: "Usage", to: "/usage" }] },
    {
      id: "alerts",
      nav: [
        { label: "Alerts", to: "/tools" },
        { label: "Attention", to: "/monitors" },
      ],
    },
    { id: "pipeline", nav: [{ label: "Queue", to: "/settings" }] },
  ]);

  expect(pages.map((page) => [page.label, page.hotkey?.join(" ") ?? null])).toEqual([
    ["Home", "G H"],
    ["Settings", "G S"],
    ["Quota", "G Q"],
    // Settings holds S.
    ["Sessions", "G E"],
    ["Usage", "G U"],
    ["Alerts", "G A"],
    // Alerts holds A.
    ["Attention", "G T"],
    // Every letter of Queue is taken, so it gets no shortcut.
    ["Queue", null],
  ]);
});

test("a shortcut on the platform's modifier names both platforms' keys for assistive technology", () => {
  expect(ariaKeyShortcuts(PALETTE_HOTKEY)).toBe("Meta+K Control+K");
  expect(ariaKeyShortcuts("?")).toBe("?");
});

test("Query keeps its G Y shortcut after Quota takes G Q", () => {
  expect(
    destinations([
      { id: "quota", nav: [{ label: "Quota", to: "/latency" }] },
      { id: "query", nav: [{ label: "Query", to: "/query" }] },
    ]).at(-1)?.hotkey,
  ).toEqual(["G", "Y"]);
});

test("a feature's settings pages are palette destinations, with a shortcut only where fixed", () => {
  expect(
    destinations([
      {
        id: "pipeline",
        settingsPages: [
          { label: "System health", icon: HeartPulseIcon, to: "/settings/pipeline" },
          { label: "Harnesses", icon: HeartPulseIcon, to: "/settings" },
        ],
      },
    ]).slice(-2),
  ).toEqual([
    // System health keeps the pipeline page's letter.
    { label: "System health", to: "/settings/pipeline", hotkey: ["G", "P"] },
    { label: "Harnesses", to: "/settings", hotkey: null },
  ]);
});

test("no nav item takes System health's G P", () => {
  expect(
    destinations([{ id: "pipeline", nav: [{ label: "Pipeline", to: "/latency" }] }]).at(-1)?.hotkey,
  ).toEqual(["G", "I"]);
});
