import { SqlParameter } from "@scry/api/model";
import { z } from "zod";
import { placeholdersOf } from "#/lib/sql-placeholders";
import { QUERY_SQL_LENGTH_MAX } from "./query-result";

/** Query links accept exact generated bindings only when every SQL placeholder agrees. */
export const querySearch = z
  .object({
    sql: z
      .string()
      .max(
        QUERY_SQL_LENGTH_MAX,
        "SQL exceeds 100,000 characters. Shorten it before running or sharing a link.",
      )
      .optional(),
    parameters: z.array(SqlParameter).default([]),
  })
  .superRefine(({ sql, parameters }, context) => {
    const placeholders = new Map<string, string>();
    for (const placeholder of placeholdersOf(sql ?? "")) {
      const previous = placeholders.get(placeholder.name);
      if (previous !== undefined && previous !== placeholder.type)
        context.addIssue({
          code: "custom",
          message: `Placeholder ${placeholder.name} has conflicting types.`,
        });
      placeholders.set(placeholder.name, placeholder.type);
    }
    const names = new Set<string>();
    for (const parameter of parameters) {
      if (names.has(parameter.name))
        context.addIssue({ code: "custom", message: `Binding ${parameter.name} is duplicated.` });
      names.add(parameter.name);
      if (placeholders.get(parameter.name) !== parameter.type)
        context.addIssue({
          code: "custom",
          message: `Binding ${parameter.name} must match a SQL placeholder and its exact type.`,
        });
    }
    for (const name of placeholders.keys()) {
      if (!names.has(name))
        context.addIssue({ code: "custom", message: `Placeholder ${name} needs a binding.` });
    }
  });

/** A runnable or saved query requires SQL and the same binding agreement as a link. */
export const queryDraft = querySearch.safeExtend({ sql: querySearch.shape.sql.unwrap() });

/** SQL and exact generated bindings restored together from a link or recent history. */
export type QueryDraft = z.output<typeof queryDraft>;

/** A local query dispatch with its recorded browser time. */
export const recentQuery = queryDraft.safeExtend({ ranAt: z.iso.datetime() });
/** A browser-local query history entry with its dispatch time. */
export type RecentQuery = z.output<typeof recentQuery>;

/** Stable identity including SQL, binding order and every exact binding string. */
export function queryIdentity(query: QueryDraft): string {
  return JSON.stringify([
    query.sql,
    query.parameters.map(({ name, type, value, default: initial }) => [name, type, value, initial]),
  ]);
}

/** Most recently run distinct queries first, bounded to this browser's last fifty. */
export function recentQueries(history: readonly QueryDraft[], query: QueryDraft): QueryDraft[] {
  const identity = queryIdentity(query);
  return [query, ...history.filter((previous) => queryIdentity(previous) !== identity)].slice(
    0,
    50,
  );
}
