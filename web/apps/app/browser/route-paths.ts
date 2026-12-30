import { z } from "zod";

// Which routes the browser checks load, apart from Playwright, so unit tests hold the parsing.

/** Every path `routeTree`, the generated route tree's source, lists in its `fullPaths`. */
export function routesOf(routeTree: string): string[] {
  const fullPaths = /fullPaths:((?:\s*\|\s*'[^']*')+)/u.exec(routeTree)?.[1];
  if (fullPaths === undefined) throw new Error("cannot find the route tree's fullPaths");
  return [...fullPaths.matchAll(/'([^']*)'/gu)].map((match) => match[1] ?? "");
}

/** A route with path parameters as a pattern its links' paths match, `/sessions/$sessionId/` as `/sessions/[^/?#]+/?`. */
export function routePattern(route: string): RegExp {
  const path = route.replace(/\/$/u, "").replaceAll(/\$[A-Za-z]+/gu, "[^/?#]+");
  return new RegExp(`^${path}/?$`, "u");
}

/** The variable through which the warm-up hands the tests the paths it found. */
export const PATHS_VARIABLE = "SCRY_BROWSER_PARAMETER_PATHS";

const ParameterPaths = z.record(z.string(), z.record(z.string(), z.string()));

/**
 * The paths the warm-up found for the routes with path parameters, by data set and route, from
 * `raw`, the variable's value; throws when the warm-up set none or set something else.
 */
export function parseParameterPaths(raw: string | undefined): z.infer<typeof ParameterPaths> {
  if (raw === undefined) throw new Error(`cannot find ${PATHS_VARIABLE}, which the warm-up sets`);
  return ParameterPaths.parse(JSON.parse(raw));
}
