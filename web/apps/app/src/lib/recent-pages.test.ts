import { afterEach, expect, test } from "vite-plus/test";
import { RECENT_PAGES_KEY, recentPages } from "./recent-pages";

afterEach(() => {
  localStorage.clear();
});

test.each([
  { name: "nothing stored", stored: null, paths: [] },
  { name: "a list of paths", stored: '["/quota","/"]', paths: ["/quota", "/"] },
  {
    name: "a list with entries that aren't paths",
    stored: '["/quota",3,null,"/"]',
    paths: ["/quota", "/"],
  },
  { name: "a value that isn't a list", stored: '{"path":"/quota"}', paths: [] },
  { name: "unreadable JSON", stored: "{not json", paths: [] },
])("recent pages read from $name", ({ stored, paths }) => {
  if (stored !== null) localStorage.setItem(RECENT_PAGES_KEY, stored);

  expect(recentPages()).toEqual(paths);
});
