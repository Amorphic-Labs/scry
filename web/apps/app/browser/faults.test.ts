// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { BAD_SQL_DETAIL } from "../dev-data/api.ts";
import { isDevHydration, isOnPurpose } from "./faults";

const BUSY = { type: "/problems/busy", detail: "ClickHouse refused the read for load" };
const BAD_SQL = { type: "/problems/invalid-request", detail: BAD_SQL_DETAIL };
const OTHER_SQL = { type: "/problems/invalid-request", detail: "Code: 62. Syntax error" };
const FAILED_READ = "/api/v0/metrics/latency.ttft_ms";
const QUERY = "/api/v0/query";

test.each([
  { dataset: "rough", method: "GET", pathname: FAILED_READ, status: 503, body: BUSY, is: true },
  {
    dataset: "rough",
    method: "GET",
    pathname: "/api/v0/metrics/usage.calls",
    status: 503,
    body: BUSY,
    is: false,
  },
  { dataset: "typical", method: "GET", pathname: FAILED_READ, status: 503, body: BUSY, is: false },
  { dataset: "rough", method: "GET", pathname: FAILED_READ, status: 503, body: null, is: false },
  { dataset: "rough", method: "POST", pathname: QUERY, status: 400, body: BAD_SQL, is: true },
  { dataset: "rough", method: "POST", pathname: QUERY, status: 400, body: OTHER_SQL, is: false },
  { dataset: "rough", method: "POST", pathname: FAILED_READ, status: 503, body: BUSY, is: false },
  {
    dataset: "rough",
    method: "POST",
    pathname: QUERY,
    status: 400,
    body: { ...BAD_SQL, type: "/problems/other" },
    is: false,
  },
  { dataset: "typical", method: "POST", pathname: QUERY, status: 400, body: BAD_SQL, is: false },
  { dataset: "rough", method: "GET", pathname: FAILED_READ, status: 500, body: BUSY, is: false },
] as const)(
  "$dataset's $status on $method $pathname is on purpose: $is",
  ({ dataset, is, ...answer }) => {
    expect(isOnPurpose(dataset, answer)).toBe(is);
  },
);

test.each([
  {
    message:
      "Hydration failed because the server rendered text didn't match the client. As a result this tree will be regenerated on the client.",
    is: true,
  },
  {
    message:
      "A tree hydrated but some attributes of the server rendered HTML didn't match the client properties.",
    is: true,
  },
  { message: "Cannot read properties of undefined (reading 'series')", is: false },
  { message: 'Encountered two children with the same key, "a".', is: false },
])("$message is a dev-only hydration mismatch: $is", ({ message, is }) => {
  expect(isDevHydration(message)).toBe(is);
});
