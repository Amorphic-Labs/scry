// @vitest-environment node
import { readFileSync } from "node:fs";
import { expect, test } from "vite-plus/test";
import { z } from "zod";
import { placeholdersOf } from "./sql-placeholders";

/** The cases the server's `placeholders` is tested with too (`crates/server/src/monitors.rs`). */
const CASES = z
  .array(z.object({ sql: z.string(), placeholders: z.array(z.tuple([z.string(), z.string()])) }))
  .parse(
    JSON.parse(
      readFileSync(
        new URL(
          "../../../../../crates/server/tests/fixtures/sql-placeholders.json",
          import.meta.url,
        ),
        "utf8",
      ),
    ),
  );

test.each(CASES)(
  "the placeholders of $sql are read as the server reads them",
  ({ sql, placeholders }) => {
    expect(placeholdersOf(sql).map(({ name, type }) => [name, type])).toEqual(placeholders);
  },
);

test("each placeholder says where it is in the text", () => {
  const sql = "SELECT '{a:UInt8}' AS 😀, {tool:String} AS b";
  expect(placeholdersOf(sql).map(({ from, to }) => sql.slice(from, to))).toEqual(["{tool:String}"]);
});
