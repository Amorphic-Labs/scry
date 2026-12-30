import type {
  CompiledSql,
  CompileRequest,
  ComparisonOutput,
  DimensionValueOutput,
  LevelOutput,
  MetricInfoOutput,
  MetricUnitOutput,
  MetricValueOutput,
  MonitorCategoryOutput,
  MonitorOutput,
  MonitorQueryOutput,
  NewMonitor,
  OnNoDataOutput,
  SeverityOutput,
  SqlParameterOutput,
} from "@scry/api/model";
import { kitValue, rawValue } from "#/lib/metric-units";
import { placeholdersOf } from "#/lib/sql-placeholders";
import type { Placeholder } from "#/lib/sql-placeholders";
import { SEVERITIES } from "./monitor-condition";

// The monitor editor's form: what it holds while a person types, and the request it makes of it.
// A threshold's numbers are text, in the unit its input shows (45 for a ratio of 0.45, GiB for
// bytes), so half-typed text stays in its input; the API checks the request again and answers a
// 422 with each field's error, which `problemFieldErrors` (#/lib/problem) places.

/** A number of seconds as a person says it: "5 min", "1 h", "90 s". */
export function secondsText(seconds: number): string {
  if (seconds % 3600 === 0) return `${seconds / 3600} h`;
  if (seconds % 60 === 0) return `${seconds / 60} min`;
  return `${seconds} s`;
}

/** One level of a threshold, as typed: where a group crosses and where it stops crossing. */
export interface LevelDraft {
  readonly value: string;
  /** Empty for the level's own value. */
  readonly resolveAt: string;
}

/** The fields of a monitor the editor doesn't change, kept as the monitor has them. */
type KeptFields = Pick<NewMonitor, "description" | "setting_key">;

/** What a monitor does with its query's rows, as the API names it: a `threshold` or a `match`. */
export type MonitorKind = MonitorOutput["condition"]["kind"];

/** What a monitor reads, as the API names it: a registry `metric` or `sql` of its own. */
export type QuerySource = MonitorOutput["query"]["source"];

/** The part of a query that reads a registry metric: the metric, its value and the filters on it. */
interface MetricReadDraft {
  readonly metricId: string;
  /** Null for a metric with one value. */
  readonly valueName: string | null;
  /** Equality filters the monitor already has; the form shows them and doesn't edit them. */
  readonly filters: readonly DimensionValueOutput[];
}

/** A query over a registry metric, as typed. */
export interface MetricQueryDraft extends MetricReadDraft {
  readonly source: "metric";
}

/** A query of SQL's own, as typed. */
export interface SqlQueryDraft {
  readonly source: "sql";
  readonly sql: string;
  /** One for each placeholder of `sql`, which the SQL's text decides (`withSql`). */
  readonly parameters: readonly SqlParameterOutput[];
  /**
   * The parameters whose placeholder the text doesn't name just now, with the value a person gave
   * them, so a placeholder broken for a keystroke or two gets its value back when it is whole.
   */
  readonly spare: readonly SqlParameterOutput[];
  /**
   * The metric query this SQL was compiled from, and the SQL and parameters it compiled to, for the
   * way back; null for SQL written without one.
   */
  readonly compiled: {
    readonly metric: MetricReadDraft;
    readonly sql: string;
    readonly parameters: readonly SqlParameterOutput[];
  } | null;
}

/** What a monitor reads, as typed. */
type QueryDraft = MetricQueryDraft | SqlQueryDraft;

/**
 * A monitor as the editor's form holds it. It keeps the fields of the kind it isn't, so switching
 * kind and back loses nothing; the request carries only the current kind's.
 */
export interface MonitorDraft {
  readonly name: string;
  readonly category: MonitorCategoryOutput;
  readonly kind: MonitorKind;
  readonly query: QueryDraft;
  /**
   * A metric monitor's dimensions, or the columns of a SQL monitor's rows that name its groups; a
   * match monitor's key columns.
   */
  readonly groupBy: readonly string[];
  /** A match monitor's alert severity. */
  readonly matchSeverity: SeverityOutput;
  readonly comparison: ComparisonOutput;
  readonly critical: LevelDraft | null;
  readonly warning: LevelDraft | null;
  readonly minCount: string;
  readonly everySeconds: number;
  readonly rangeSeconds: number;
  readonly delaySeconds: string;
  readonly triggerAfterRuns: string;
  readonly triggerFromRuns: string;
  readonly onNoData: OnNoDataOutput;
  readonly isPerGroup: boolean;
  readonly kept: KeptFields;
}

/** The form's fields, as the API's JSON pointers name them without the leading slash. */
const MONITOR_FIELD_NAMES = [
  "name",
  "category",
  "query/metric_id",
  "query/value_name",
  "query/sql",
  "group_by",
  "condition/min_count",
  "condition/thresholds/critical/value",
  "condition/thresholds/critical/resolve_at",
  "condition/thresholds/warning/value",
  "condition/thresholds/warning/resolve_at",
  "range_seconds",
  "every_seconds",
  "delay_seconds",
  "trigger_after_runs",
  "trigger_from_runs",
  "form",
] as const;

/** A field of the form, or `form` for an error no one field owns. */
export type MonitorField = (typeof MONITOR_FIELD_NAMES)[number];

/** Each field by the pointer a 422 names it with. */
export const MONITOR_FIELDS: ReadonlyMap<string, MonitorField> = new Map(
  MONITOR_FIELD_NAMES.map((name) => [name, name]),
);

/** A new monitor's form: a critical level to fill in, and the API's usual schedule. */
export const NEW_DRAFT: MonitorDraft = {
  name: "",
  category: "behaviour",
  kind: "threshold",
  query: { source: "metric", metricId: "", valueName: null, filters: [] },
  groupBy: [],
  matchSeverity: "critical",
  comparison: "at_least",
  critical: { value: "", resolveAt: "" },
  warning: null,
  minCount: "0",
  everySeconds: 60,
  rangeSeconds: 3600,
  delaySeconds: "60",
  triggerAfterRuns: "1",
  triggerFromRuns: "1",
  onNoData: "resolve",
  isPerGroup: true,
  kept: { description: "", setting_key: null },
};

/** A SQL query with nothing written yet. */
export const EMPTY_SQL_QUERY: SqlQueryDraft = {
  source: "sql",
  sql: "",
  parameters: [],
  spare: [],
  compiled: null,
};

/** A new match monitor's form: SQL to write, and Critical alerts. */
export const NEW_MATCH_DRAFT: MonitorDraft = {
  ...NEW_DRAFT,
  kind: "match",
  query: EMPTY_SQL_QUERY,
};

/** A new monitor's form of each kind. */
export const NEW_DRAFTS = {
  threshold: NEW_DRAFT,
  match: NEW_MATCH_DRAFT,
} as const satisfies Record<MonitorKind, MonitorDraft>;

/** Every kind of monitor, in the order the form offers them. */
export const MONITOR_KINDS: readonly MonitorKind[] = Object.values(NEW_DRAFTS).map(
  ({ kind }) => kind,
);

/** The columns a match monitor's key defaults to, when its rows have them. */
const DEFAULT_KEY_COLUMNS = ["session_id", "turn_id", "call_id"] as const;

/**
 * `draft` keyed by whichever of the session, turn and call columns `columns` has, unless it has a
 * key already.
 */
export function withDefaultKey(draft: MonitorDraft, columns: readonly string[]): MonitorDraft {
  if (draft.groupBy.length > 0) return draft;
  return { ...draft, groupBy: DEFAULT_KEY_COLUMNS.filter((name) => columns.includes(name)) };
}

/** The metric's value `valueName` names, or its only one when the monitor names none. */
export function metricValue(
  metric: MetricInfoOutput | undefined,
  valueName: string | null,
): MetricValueOutput | undefined {
  if (metric === undefined) return undefined;
  if (valueName !== null) return metric.values.find((value) => value.name === valueName);
  return metric.values.length === 1 ? metric.values[0] : undefined;
}

/**
 * The metric `query` reads, or for SQL compiled from a metric the one it came from; null for SQL
 * written without one.
 */
function metricReadOf(query: QueryDraft): MetricReadDraft | null {
  return query.source === "metric" ? query : (query.compiled?.metric ?? null);
}

/** The metric `metricId` names, or undefined when none is picked or the registry lacks it. */
export function metricById(
  metrics: readonly MetricInfoOutput[],
  metricId: string,
): MetricInfoOutput | undefined {
  return metrics.find((candidate) => candidate.id === metricId);
}

/**
 * The unit `draft` reads in; null for SQL, whose unit scry doesn't know, and while a metric is
 * unknown, so its numbers stay as typed.
 */
export function draftUnit(
  draft: MonitorDraft,
  metrics: readonly MetricInfoOutput[],
): MetricUnitOutput | null {
  const { query } = draft;
  if (query.source === "sql") return null;
  return metricValue(metricById(metrics, query.metricId), query.valueName)?.unit ?? null;
}

const GIB = 2 ** 30;

// The smallest bytes level, one byte, is 2^-30 GiB: 25 digits after the point, as many as it takes
// to read back as the same double. 30 leaves room.
const MAX_FRACTION_DIGITS = 30;

/** A number as an input shows it: no exponent, no grouping, and every digit it has. */
const inputNumber = new Intl.NumberFormat("en-US", {
  useGrouping: false,
  maximumFractionDigits: MAX_FRACTION_DIGITS,
});

/**
 * `value` of `unit` as an input shows it: as the chart kit does, except bytes, which are typed in
 * GiB, the size the condition's sentence names.
 */
function inputValue(value: number, unit: MetricUnitOutput): number {
  return unit === "bytes" ? value / GIB : kitValue(value, unit);
}

/** The inverse of `inputValue`. */
function metricValueOfInput(input: number, unit: MetricUnitOutput): number {
  return unit === "bytes" ? input * GIB : rawValue(input, unit);
}

/** What follows a number in its input, naming the unit `inputValue` gives it in; null for none. */
export const UNIT_SUFFIXES = {
  nano_usd: "USD",
  ratio: "%",
  percent: "%",
  milliseconds: "ms",
  seconds: "s",
  hours: "h",
  tokens: "tokens",
  tokens_per_second: "tok/s",
  multiple: "×",
  count: null,
  unix_seconds: null,
  bytes: "GiB",
} as const satisfies Record<MetricUnitOutput, string | null>;

/** `value`, as the metric holds it, as the text of an input. */
function inputText(value: number, unit: MetricUnitOutput | null): string {
  if (unit === null) return inputNumber.format(value);
  const shown = inputValue(value, unit);
  // Dividing by a power of ten leaves float noise that 12 digits drop; a size scales exactly.
  const isNoisy = unit === "nano_usd" || unit === "ratio";
  return inputNumber.format(isNoisy ? Number(shown.toPrecision(12)) : shown);
}

function levelDraft(level: LevelOutput | null, unit: MetricUnitOutput | null): LevelDraft | null {
  if (level === null) return null;
  return {
    value: inputText(level.value, unit),
    resolveAt: level.resolve_at === null ? "" : inputText(level.resolve_at, unit),
  };
}

/** `query` as the form holds it. */
function queryDraft(query: MonitorQueryOutput): QueryDraft {
  if (query.source === "sql") {
    return {
      source: "sql",
      sql: query.sql,
      parameters: query.parameters,
      spare: [],
      compiled: null,
    };
  }
  return {
    source: "metric",
    metricId: query.metric_id,
    valueName: query.value_name,
    filters: query.filters,
  };
}

/** The fields of a draft that belong to one kind of condition. */
type ConditionDraft = Pick<
  MonitorDraft,
  "matchSeverity" | "comparison" | "critical" | "warning" | "minCount"
>;

/**
 * The condition's fields of a draft: a threshold monitor's own, with its numbers in `unit`, over a
 * new monitor's severity, or a match monitor's severity over a new monitor's threshold fields.
 */
function conditionDraft(
  condition: MonitorOutput["condition"],
  unit: MetricUnitOutput | null,
): ConditionDraft {
  switch (condition.kind) {
    case "threshold":
      return {
        matchSeverity: NEW_DRAFT.matchSeverity,
        comparison: condition.comparison,
        critical: levelDraft(condition.thresholds.critical, unit),
        warning: levelDraft(condition.thresholds.warning, unit),
        minCount: String(condition.min_count),
      };
    case "match":
      return {
        matchSeverity: condition.severity,
        comparison: NEW_DRAFT.comparison,
        critical: NEW_DRAFT.critical,
        warning: NEW_DRAFT.warning,
        minCount: NEW_DRAFT.minCount,
      };
    default: {
      const unknown: never = condition;
      throw new Error(`cannot draft condition ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * The form of `monitor`, its numbers in the unit its metric in `metrics` reads in. A match monitor
 * has the fields of a threshold one a new monitor has, and a threshold monitor Critical alerts.
 */
export function draftOf(
  monitor: MonitorOutput,
  metrics: readonly MetricInfoOutput[],
): MonitorDraft {
  const { condition, query } = monitor;
  const unit =
    query.source === "sql"
      ? null
      : (metricValue(metricById(metrics, query.metric_id), query.value_name)?.unit ?? null);
  return {
    ...conditionDraft(condition, unit),
    name: monitor.name,
    category: monitor.category,
    kind: condition.kind,
    query: queryDraft(query),
    groupBy: monitor.group_by,
    everySeconds: monitor.every_seconds,
    rangeSeconds: monitor.range_seconds,
    delaySeconds: String(monitor.delay_seconds),
    triggerAfterRuns: String(monitor.trigger_after_runs),
    triggerFromRuns: String(monitor.trigger_from_runs),
    onNoData: monitor.on_no_data,
    isPerGroup: monitor.is_per_group,
    kept: { description: monitor.description, setting_key: monitor.setting_key },
  };
}

/**
 * `draft` reading `metric`: its value is the metric's only one, or the first of several, it groups
 * by the dimensions the metric requires, which no monitor may drop, and it keeps the filters on the
 * dimensions the metric has.
 */
export function withMetric(draft: MonitorDraft, metric: MetricInfoOutput): MonitorDraft {
  const [first] = metric.values;
  const filters = metricReadOf(draft.query)?.filters ?? [];
  return {
    ...draft,
    query: {
      source: "metric",
      metricId: metric.id,
      valueName: metric.values.length > 1 && first !== undefined ? first.name : null,
      filters: filters.filter(({ dimension }) =>
        metric.dimensions.some(({ name }) => name === dimension),
      ),
    },
    groupBy: metric.dimensions.filter((dimension) => dimension.is_required).map(({ name }) => name),
  };
}

// A decimal number or a count, with length caps that keep a count inside 2^53 and the pattern
// cheap on pasted text; a decimal's fraction takes the digits `inputText` writes.
const DECIMAL = new RegExp(`^-?\\d{1,15}(?:\\.\\d{1,${MAX_FRACTION_DIGITS}})?$`, "u");
const COUNT = /^\d{1,15}$/u;

/** `text` as a number; null when it isn't a plain decimal. */
function decimal(text: string): number | null {
  const trimmed = text.trim();
  return DECIMAL.test(trimmed) ? Number(trimmed) : null;
}

/** `text` as a whole number; null when it isn't one. */
export function wholeNumber(text: string): number | null {
  const trimmed = text.trim();
  return COUNT.test(trimmed) ? Number(trimmed) : null;
}

/** A level the form reads: where it crosses and stops, as the metric holds them. */
interface ParsedLevel {
  readonly value: number;
  /** Null for the level's own value. */
  readonly resolveAt: number | null;
}

/** What a draft says about when a group crosses, as the metric holds the numbers. */
export interface ParsedCondition {
  readonly comparison: ComparisonOutput;
  readonly critical: ParsedLevel | null;
  readonly warning: ParsedLevel | null;
  /** 0 for no minimum. */
  readonly minCount: number;
}

function parsedLevel(level: LevelDraft | null, unit: MetricUnitOutput | null): ParsedLevel | null {
  if (level === null) return null;
  const value = decimal(level.value);
  const resolveAt = level.resolveAt.trim() === "" ? null : decimal(level.resolveAt);
  if (value === null || (resolveAt === null && level.resolveAt.trim() !== "")) return null;
  const asRaw = (input: number) => (unit === null ? input : metricValueOfInput(input, unit));
  return { value: asRaw(value), resolveAt: resolveAt === null ? null : asRaw(resolveAt) };
}

/**
 * The condition `draft` says in `unit`, for the preview while it is typed: a level whose text isn't
 * a number is left out, and a minimum that isn't a count is 0.
 */
export function parsedCondition(
  draft: MonitorDraft,
  unit: MetricUnitOutput | null,
): ParsedCondition {
  return {
    comparison: draft.comparison,
    critical: parsedLevel(draft.critical, unit),
    warning: parsedLevel(draft.warning, unit),
    minCount: wholeNumber(draft.minCount) ?? 0,
  };
}

/** `sql`'s placeholders, once each by name, the first spelling of a name's type kept. */
function distinctPlaceholders(sql: string): Placeholder[] {
  const found = new Map<string, Placeholder>();
  for (const placeholder of placeholdersOf(sql)) {
    if (!found.has(placeholder.name)) found.set(placeholder.name, placeholder);
  }
  return [...found.values()];
}

/**
 * The parameters that run `sql` as written: a value for each of its placeholders, from the draft's
 * parameter of that name; null while one has none, since the draft's SQL has moved on from `sql`.
 */
export function parametersOf(
  sql: string,
  parameters: readonly SqlParameterOutput[],
): SqlParameterOutput[] | null {
  const read: SqlParameterOutput[] = [];
  for (const { name, type } of distinctPlaceholders(sql)) {
    const kept = parameters.find((parameter) => parameter.name === name);
    if (kept === undefined) return null;
    read.push({ ...kept, type });
  }
  return read;
}

/**
 * `draft` reading `sql`, with a parameter for each of its placeholders: a name the draft had keeps
 * its value and default, and so does one that came back after the text stopped naming it.
 */
export function withSql(draft: MonitorDraft, sql: string): MonitorDraft {
  const { query } = draft;
  const before = query.source === "sql" ? [...query.parameters, ...query.spare] : [];
  const parameters = distinctPlaceholders(sql).map(({ name, type }) => {
    const kept = before.find((parameter) => parameter.name === name);
    return { name, type, value: kept?.value ?? "", default: kept?.default ?? "" };
  });
  // A parameter nobody gave a value is no loss to forget, so spare ones are only what was set.
  const spare = before.filter(
    (parameter) =>
      !parameters.some(({ name }) => name === parameter.name) &&
      (parameter.value !== "" || parameter.default !== ""),
  );
  return {
    ...draft,
    query: {
      source: "sql",
      sql,
      parameters,
      spare,
      compiled: query.source === "sql" ? query.compiled : null,
    },
  };
}

/** `draft`'s levels read in `from`, as they would read in `to`; a level that isn't a number stays. */
function withLevelsInUnit(
  draft: MonitorDraft,
  from: MetricUnitOutput | null,
  to: MetricUnitOutput | null,
): MonitorDraft {
  const level = (typed: LevelDraft | null): LevelDraft | null => {
    const parsed = parsedLevel(typed, from);
    if (typed === null || parsed === null) return typed;
    return {
      value: inputText(parsed.value, to),
      resolveAt: parsed.resolveAt === null ? "" : inputText(parsed.resolveAt, to),
    };
  };
  return { ...draft, critical: level(draft.critical), warning: level(draft.warning) };
}

/**
 * The request that compiles the metric query `draft` reads, or for SQL the metric it came from, to
 * SQL; null when there is no metric to compile.
 */
export function compileRequestOf(draft: MonitorDraft): CompileRequest | null {
  const read = metricReadOf(draft.query);
  if (read === null || read.metricId === "") return null;
  return {
    query: {
      source: "metric",
      metric_id: read.metricId,
      value_name: read.valueName,
      filters: [...read.filters],
    },
    group_by: [...draft.groupBy],
  };
}

/**
 * `draft` reading `compiled`, the SQL of the metric it read: SQL's numbers have no unit, so its
 * levels read as the metric holds them. The metric's own fields stay, for the way back.
 */
export function withCompiledSql(
  draft: MonitorDraft,
  compiled: CompiledSql,
  metrics: readonly MetricInfoOutput[],
): MonitorDraft {
  const metric = metricReadOf(draft.query);
  return {
    ...withLevelsInUnit(draft, draftUnit(draft, metrics), null),
    query: {
      source: "sql",
      sql: compiled.sql,
      parameters: compiled.parameters,
      spare: [],
      compiled:
        metric === null ? null : { metric, sql: compiled.sql, parameters: compiled.parameters },
    },
  };
}

/**
 * Whether going back to the metric would drop what a person wrote: SQL or parameter values that
 * aren't the compiled ones, which the metric query rebuilds.
 */
export function isSqlWritten(query: SqlQueryDraft): boolean {
  const { compiled } = query;
  if (query.sql.trim() === "") return false;
  if (compiled === null || query.sql !== compiled.sql) return true;
  const { parameters } = query;
  return (
    parameters.length !== compiled.parameters.length ||
    parameters.some(({ name, value, default: fallback }, at) => {
      const own = compiled.parameters[at];
      return name !== own?.name || value !== own.value || fallback !== own.default;
    })
  );
}

/**
 * `draft` reading its metric again, the SQL edits dropped: its levels read in the metric's unit,
 * and it groups by the dimensions it kept that the metric has, and by those the metric requires.
 */
export function withMetricRestored(
  draft: MonitorDraft,
  metrics: readonly MetricInfoOutput[],
): MonitorDraft {
  const read = metricReadOf(draft.query) ?? { metricId: "", valueName: null, filters: [] };
  const metric = metricById(metrics, read.metricId);
  const unit = metricValue(metric, read.valueName)?.unit ?? null;
  const groupBy =
    metric === undefined
      ? []
      : metric.dimensions
          .filter(({ name, is_required: isRequired }) => isRequired || draft.groupBy.includes(name))
          .map(({ name }) => name);
  const query: MetricQueryDraft = {
    source: "metric",
    metricId: read.metricId,
    valueName: read.valueName,
    filters: read.filters,
  };
  return withLevelsInUnit({ ...draft, query, groupBy }, null, unit);
}

/** What checking a draft finds: the request that saves it, or each field's error. */
export type DraftCheck =
  | { readonly outcome: "valid"; readonly request: NewMonitor }
  | { readonly outcome: "invalid"; readonly errors: ReadonlyMap<MonitorField, string> };

const NOT_A_NUMBER = "Enter a number, such as 50";
const NOT_A_COUNT = "Enter a whole number, such as 3";

/** The fields of `draft` whose text isn't what its field takes, each with what to enter. */
function textErrors(draft: MonitorDraft): Map<MonitorField, string> {
  const errors = new Map<MonitorField, string>();
  if (draft.name.trim() === "") errors.set("name", "Enter a name");
  const { query } = draft;
  if (query.source === "metric" && query.metricId === "") {
    errors.set("query/metric_id", "Pick a metric");
  }
  if (query.source === "sql" && query.sql.trim() === "") errors.set("query/sql", "Enter the SQL");
  // A match monitor keeps its threshold fields only for the way back, so they aren't checked.
  const counts: Array<readonly [MonitorField, string]> = [
    ["delay_seconds", draft.delaySeconds],
    ["trigger_after_runs", draft.triggerAfterRuns],
    ["trigger_from_runs", draft.triggerFromRuns],
  ];
  if (draft.kind === "threshold") {
    for (const severity of SEVERITIES) {
      const level = draft[severity];
      if (level === null) continue;
      if (decimal(level.value) === null) {
        errors.set(`condition/thresholds/${severity}/value`, NOT_A_NUMBER);
      }
      if (level.resolveAt.trim() !== "" && decimal(level.resolveAt) === null) {
        errors.set(`condition/thresholds/${severity}/resolve_at`, NOT_A_NUMBER);
      }
    }
    if (draft.critical === null && draft.warning === null) {
      errors.set("form", "Set a critical or a warning level");
    }
    counts.push(["condition/min_count", draft.minCount]);
  }
  for (const [field, text] of counts) {
    if (wholeNumber(text) === null) errors.set(field, NOT_A_COUNT);
  }
  return errors;
}

/** The query a draft saves; a parameter with no default takes its value as one. */
function queryRequest({ query }: MonitorDraft): NewMonitor["query"] {
  if (query.source === "sql") {
    return {
      source: "sql",
      sql: query.sql,
      parameters: query.parameters.map((parameter) => ({
        ...parameter,
        default: parameter.default === "" ? parameter.value : parameter.default,
      })),
    };
  }
  return {
    source: "metric",
    metric_id: query.metricId,
    value_name: query.valueName,
    filters: [...query.filters],
  };
}

/** The threshold condition `draft` says, with the numbers in the metric's own unit. */
function thresholdCondition(
  draft: MonitorDraft,
  metrics: readonly MetricInfoOutput[],
): NewMonitor["condition"] {
  const condition = parsedCondition(draft, draftUnit(draft, metrics));
  const level = (parsed: ParsedLevel | null) =>
    parsed === null ? null : { value: parsed.value, resolve_at: parsed.resolveAt };
  return {
    kind: "threshold",
    comparison: condition.comparison,
    min_count: condition.minCount,
    thresholds: { critical: level(condition.critical), warning: level(condition.warning) },
  };
}

/** The condition `draft` says, of its own kind. */
function conditionRequest(
  draft: MonitorDraft,
  metrics: readonly MetricInfoOutput[],
): NewMonitor["condition"] {
  switch (draft.kind) {
    case "threshold":
      return thresholdCondition(draft, metrics);
    case "match":
      return { kind: "match", severity: draft.matchSeverity };
    default: {
      const unknown: never = draft.kind;
      throw new Error(`cannot save condition kind ${String(unknown)}`);
    }
  }
}

/**
 * Checks `draft` over `metrics`: the request that saves a monitor of its kind that fires per group
 * at its levels, or per row at its severity, with a threshold's numbers in the metric's own unit,
 * or what is wrong with the text. The request runs the monitor and doesn't snooze it, as a new
 * monitor does; the switch and the snooze of an existing one are the monitor's to keep, so a save
 * lays them over the request.
 */
export function checkDraft(draft: MonitorDraft, metrics: readonly MetricInfoOutput[]): DraftCheck {
  const errors = textErrors(draft);
  if (errors.size > 0) return { outcome: "invalid", errors };
  return {
    outcome: "valid",
    request: {
      name: draft.name.trim(),
      category: draft.category,
      condition: conditionRequest(draft, metrics),
      query: queryRequest(draft),
      group_by: [...draft.groupBy],
      range_seconds: draft.rangeSeconds,
      every_seconds: draft.everySeconds,
      delay_seconds: Number(draft.delaySeconds.trim()),
      trigger_after_runs: Number(draft.triggerAfterRuns.trim()),
      trigger_from_runs: Number(draft.triggerFromRuns.trim()),
      on_no_data: draft.onNoData,
      is_per_group: draft.isPerGroup,
      is_enabled: true,
      disabled_until: null,
      description: draft.kept.description,
      // Only a setup monitor names a setting, so a category that leaves Setup lets go of it.
      setting_key: draft.category === "setup" ? draft.kept.setting_key : null,
    },
  };
}

/** `name` with " copy" after it, numbered when a monitor of `taken` names has it already. */
function copyName(name: string, taken: ReadonlySet<string>): string {
  const first = `${name} copy`;
  if (!taken.has(first)) return first;
  for (let copyNumber = 2; ; copyNumber += 1) {
    const candidate = `${first} ${copyNumber}`;
    if (!taken.has(candidate)) return candidate;
  }
}

/**
 * The request that creates a copy of what `request` saves, under a name no monitor of `taken`
 * names has. The copy is off without an inherited snooze, ready to run when it is turned on.
 */
export function copyRequest(request: NewMonitor, taken: ReadonlySet<string>): NewMonitor {
  return {
    ...request,
    name: copyName(request.name, taken),
    is_enabled: false,
    disabled_until: null,
  };
}
