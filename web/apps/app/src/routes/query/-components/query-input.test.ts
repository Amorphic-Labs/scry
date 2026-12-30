// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { queryDraft, queryIdentity, querySearch, recentQueries } from "./query-input";

const binding = { name: "n", type: "UInt64", value: "9007199254740993", default: "01" };

test("bindings retain exact strings and repeated same-type placeholders need one binding", () => {
  const query = {
    sql: "SELECT {n:UInt64}, {n:UInt64}, {d:Decimal(20, 4)}, {s:String}, '{ignored:String}'",
    parameters: [
      binding,
      { name: "d", type: "Decimal(20, 4)", value: "001.2300", default: "0.0000" },
      { name: "s", type: "String", value: "", default: "雪 🌍 " },
    ],
  };
  expect(queryDraft.parse(query)).toEqual(query);
  expect(querySearch.parse({ sql: "SELECT 1" })).toEqual({ sql: "SELECT 1", parameters: [] });
  expect(querySearch.parse({})).toEqual({ parameters: [] });
  expect(queryDraft.safeParse({}).success).toBe(false);
});

test.each([
  { sql: "SELECT {n:UInt64}" },
  { sql: "SELECT {n:UInt64}", parameters: [] },
  { sql: "SELECT {n:UInt64}", parameters: [binding, binding] },
  { sql: "SELECT {n:UInt64}", parameters: [{ ...binding, name: "extra" }] },
  { sql: "SELECT {n:Int64}", parameters: [binding] },
  { sql: "SELECT {n:UInt64}, {n:Int64}", parameters: [binding] },
  { parameters: [binding] },
  { sql: "", parameters: [binding] },
  { sql: "SELECT 1", parameters: [binding] },
  { sql: "SELECT {n:UInt64}", parameters: [{ name: "n", type: "UInt64", default: "1" }] },
  { sql: "SELECT {n:UInt64}", parameters: [{ ...binding, value: 1 }] },
  { sql: "SELECT {n:UInt64}", parameters: "invalid" },
])("rejects malformed or incomplete binding agreement %j", (query) => {
  expect(querySearch.safeParse(query).success).toBe(false);
});

test("history identity includes types, exact values and defaults without parsing ClickHouse values", () => {
  const first = { sql: "SELECT {n:UInt64}", parameters: [binding] };
  const changedValue = { ...first, parameters: [{ ...binding, value: "9007199254740994" }] };
  const changedDefault = { ...first, parameters: [{ ...binding, default: "1" }] };
  const changedType = { sql: "SELECT {n:String}", parameters: [{ ...binding, type: "String" }] };
  expect(new Set([first, changedValue, changedDefault, changedType].map(queryIdentity)).size).toBe(
    4,
  );
  expect(recentQueries([changedValue, first, changedDefault, changedType], first)).toEqual([
    first,
    changedValue,
    changedDefault,
    changedType,
  ]);
  expect(
    queryDraft.parse({ ...first, parameters: [{ ...binding, value: "bad-number" }] }).parameters[0]
      ?.value,
  ).toBe("bad-number");
});
