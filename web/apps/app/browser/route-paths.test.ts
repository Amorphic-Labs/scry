// @vitest-environment node
import { readFileSync } from "node:fs";
import { expect, test } from "vite-plus/test";
import { parseParameterPaths, routePattern, routesOf } from "./route-paths";

test("the routes are the route tree's full paths, and a tree without them fails by name", () => {
  expect(
    routesOf("fullPaths:\n    | '/'\n    | '/sessions/$sessionId/'\n  fileRoutesByTo"),
  ).toEqual(["/", "/sessions/$sessionId/"]);
  expect(() => routesOf("export interface FileRoutesByPath {}")).toThrow(
    "cannot find the route tree's fullPaths",
  );
});

test("the app's route tree lists its routes", () => {
  const routeTree = readFileSync(new URL("../src/routeTree.gen.ts", import.meta.url), "utf8");
  expect(routesOf(routeTree)).toEqual(expect.arrayContaining(["/", "/sessions/$sessionId/"]));
});

test("a route's pattern matches its paths with or without a trailing slash, not a query", () => {
  const pattern = routePattern("/sessions/$sessionId/");
  expect(
    ["/sessions/abc", "/sessions/abc/", "/sessions/abc?tab=x"].map((path) => pattern.test(path)),
  ).toEqual([true, true, false]);
});

test.each([
  { raw: undefined, error: "cannot find SCRY_BROWSER_PARAMETER_PATHS, which the warm-up sets" },
  { raw: '{"typical":{"/sessions/$sessionId/":3}}', error: "expected string" },
  { raw: '{"typical":null}', error: "expected record" },
])("the warm-up's paths $raw fail to parse", ({ raw, error }) => {
  expect(() => parseParameterPaths(raw)).toThrow(error);
});

test("the warm-up's paths parse by data set and route", () => {
  expect(parseParameterPaths('{"rough":{"/sessions/$sessionId/":"/sessions/abc"}}')).toEqual({
    rough: { "/sessions/$sessionId/": "/sessions/abc" },
  });
});
