import type {
  CompiledSqlOutput,
  MonitorOutput,
  SqlParameter,
  SqlParameterOutput,
} from "@scry/api/model";
import { expectTypeOf } from "vite-plus/test";
import type { z } from "zod";
import type { querySearch, QueryDraft } from "./query-input";

expectTypeOf<NonNullable<z.input<typeof querySearch>["parameters"]>>().toEqualTypeOf<
  SqlParameter[]
>();
expectTypeOf<QueryDraft["parameters"]>().toEqualTypeOf<SqlParameterOutput[]>();
expectTypeOf<CompiledSqlOutput["parameters"]>().toEqualTypeOf<QueryDraft["parameters"]>();
expectTypeOf<Extract<MonitorOutput["query"], { source: "sql" }>["parameters"]>().toEqualTypeOf<
  QueryDraft["parameters"]
>();
