import type {
  MetricUnitOutput,
  OnNoDataOutput,
  QueryResultOutput,
  SeverityOutput,
} from "@scry/api/model";
import { z } from "zod";
import { NO_VALUE } from "#/components/charts/format";
import SirenIcon from "lucide-react/icons/siren";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import type { LucideIcon } from "lucide-react";
import { SEVERITY_LABELS } from "#/lib/monitor-rows";
import { valueText } from "./monitor-value";
import type { ParsedCondition } from "./monitor-draft";

/** Every severity, critical first. */
export const SEVERITIES = ["critical", "warning"] as const satisfies readonly SeverityOutput[];

/** Each severity's icon beside its name. */
export const SEVERITY_ICONS = {
  critical: SirenIcon,
  warning: TriangleAlertIcon,
} as const satisfies Record<SeverityOutput, LucideIcon>;

/** What a monitor does to an open alert when its query returns no data, as a person names it. */
export const NO_DATA_LABELS = {
  keep: "Keep",
  resolve: "Resolve",
  alert: "Alert",
} as const satisfies Record<OnNoDataOutput, string>;

/** What stands for the preview and the key columns of a match monitor over a metric. */
export const MATCH_OVER_METRIC =
  "A match monitor over a metric opens an alert for every group with data. Switch its query to SQL to preview the rows it matches.";

/** One group of a query's answer: its dimensions' values, its value and the samples behind it. */
export interface GroupRow {
  readonly labels: readonly string[];
  /** Null when the group's value can't be computed, such as a rate over no records. */
  readonly value: number | null;
  readonly samples: number;
}

const groupCells = z.object({
  samples: z.number(),
  value: z.number().nullable(),
});

/** A cell as text: a string as it is, a missing value as a dash, anything else as JSON. */
export function labelOf(cell: unknown): string {
  if (cell === null || cell === undefined) return NO_VALUE;
  return typeof cell === "string" ? cell : JSON.stringify(cell);
}

/**
 * The groups of a query's answer: one per row, whose group is the cells of `groupColumns`. A query
 * without `samples` counts none, as a run does. Null for an answer that isn't one row per group:
 * a metric answer promises it, and a SQL one lacks a column `missingColumn` names.
 */
export function groupRows(
  result: QueryResultOutput,
  groupColumns: readonly string[],
): GroupRow[] | null {
  const valueAt = result.columns.indexOf("value");
  const samplesAt = result.columns.indexOf("samples");
  const dimensionAts = groupColumns.map((name) => result.columns.indexOf(name));
  const rows: GroupRow[] = [];
  for (const row of result.rows) {
    const cells = groupCells.safeParse({
      samples: samplesAt === -1 ? 0 : row[samplesAt],
      value: row[valueAt],
    });
    if (!cells.success) return null;
    rows.push({ ...cells.data, labels: dimensionAts.map((at) => labelOf(row[at])) });
  }
  return rows;
}

/**
 * The first column a SQL monitor's rows need that `result` lacks: its group columns, `value`, and
 * `samples` once the condition has a minimum; undefined when it has them all.
 */
export function missingColumn(
  result: QueryResultOutput,
  groupColumns: readonly string[],
  condition: Pick<ParsedCondition, "minCount">,
): string | undefined {
  const needed = [...groupColumns, "value", ...(condition.minCount > 0 ? ["samples"] : [])];
  return needed.find((name) => !result.columns.includes(name));
}

/**
 * The severity of the level `row` crosses under `condition`, as a run would judge it: the highest
 * level its value reaches, once it has the minimum samples; null when it crosses none, or has no
 * value.
 */
export function crossingOf(row: GroupRow, condition: ParsedCondition): SeverityOutput | null {
  const { value, samples } = row;
  if (value === null || !Number.isFinite(value) || samples < condition.minCount) return null;
  const isMet = (level: number) =>
    condition.comparison === "at_least" ? value >= level : value <= level;
  if (condition.critical !== null && isMet(condition.critical.value)) return "critical";
  if (condition.warning !== null && isMet(condition.warning.value)) return "warning";
  return null;
}

/** One level of the condition said in words, such as "a group's value is at least 50%, …". */
export interface ConditionClause {
  readonly severity: SeverityOutput;
  readonly text: string;
}

/**
 * The condition as one clause per level set, critical first, each saying when a group crosses it
 * and when it stops: "when a group's value is at least 50%, resolving once it is back below 40%".
 */
export function conditionClauses(
  condition: ParsedCondition,
  unit: MetricUnitOutput | null,
): ConditionClause[] {
  const side =
    condition.comparison === "at_least"
      ? { cross: "at least", back: "below" }
      : { cross: "at most", back: "above" };
  const clause = (severity: SeverityOutput): ConditionClause[] => {
    const parsed = condition[severity];
    if (parsed === null) return [];
    const crossAt = valueText(parsed.value, unit);
    const resolveAt = valueText(parsed.resolveAt ?? parsed.value, unit);
    return [
      {
        severity,
        text: `when a group's value is ${side.cross} ${crossAt}, resolving once it is back ${side.back} ${resolveAt}`,
      },
    ];
  };
  return [...clause("critical"), ...clause("warning")];
}

/** What decides a match monitor's alerts: its key columns, and whether each key gets its own. */
export interface MatchAlerts {
  readonly keyColumns: readonly string[];
  readonly isPerGroup: boolean;
}

/**
 * How many alerts a run opens over `result` for a match monitor: one per distinct key, or when the
 * monitor isn't per group, one for all rows; none without a row.
 */
export function matchAlertCount(
  result: QueryResultOutput,
  { keyColumns, isPerGroup }: MatchAlerts,
): number {
  if (!isPerGroup) return Math.min(result.rows.length, 1);
  const keyAts = keyColumns.map((name) => result.columns.indexOf(name));
  return new Set(result.rows.map((row) => JSON.stringify(keyAts.map((at) => row[at])))).size;
}

const keyListFormat = new Intl.ListFormat("en", { style: "long", type: "conjunction" });

/**
 * A match monitor's condition in words: "Every row opens a Critical alert, one per call_id.", or
 * "Any row opens one Critical alert for all of them." when it isn't per group.
 */
export function matchSentence(
  severity: SeverityOutput,
  { keyColumns, isPerGroup }: MatchAlerts,
): string {
  const label = SEVERITY_LABELS[severity];
  if (!isPerGroup) return `Any row opens one ${label} alert for all of them.`;
  const keys =
    keyColumns.length === 0 ? "one for all rows" : `one per ${keyListFormat.format(keyColumns)}`;
  return `Every row opens a ${label} alert, ${keys}.`;
}
