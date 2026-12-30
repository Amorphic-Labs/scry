import { windowLabel } from "./quota-window";
import { displayTag } from "./display-tag";
import { numberedNames } from "./numbered-names";
import { modelName } from "./model-name";
import { subagentTypeName } from "./subagent-type";
import type { MetricResponseOutput, RouteHintOutput } from "@scry/api/model";
import { NO_VALUE } from "#/components/charts/format";
import type { TimeSeriesData } from "#/components/charts/options";
import { harnessName, isHarness } from "./harness";

/** One dimension and its raw value in an alert or monitor group. */
export interface GroupDimension {
  readonly dimension: string;
  readonly value: string;
}

/** Account labels keyed by `<harness>\u0000<account>`. Only local fallbacks may omit the harness. */
export type AccountDisplayNames = ReadonlyMap<string, string>;

/** An empty lookup when no quota hint is loaded or needed. */
export const NO_ACCOUNT_NAMES: AccountDisplayNames = new Map();

/** Options for formatting a group's dimensions into a single display line. */
export interface FormatGroupOptions {
  readonly accountNames?: AccountDisplayNames;
  /** Dimensions to omit from the formatted label (such as `session_id` when shown separately). */
  readonly exclude?: readonly string[];
  /** Label when the group has no dimensions left after exclusions. */
  readonly emptyLabel?: string;
  /** Separator between a dimension name and value when the prefix is kept. */
  readonly separator?: " " | ": ";
}

const SHORT_ACCOUNT_LENGTH = 8;

function accountLookupKey(harness: string, account: string): string {
  return `${harness}\u0000${account}`;
}

/**
 * Builds a lookup from `(harness, account)` to its email display name from a quota route hint,
 * skipping options without both a non-empty account id and a non-empty email.
 */
export function accountDisplayNames(hint: RouteHintOutput | undefined): AccountDisplayNames {
  if (hint === undefined || hint.options.length === 0) return NO_ACCOUNT_NAMES;
  const names = new Map<string, string>();
  for (const option of hint.options) {
    if (option.account === null || option.account === "" || option.email === null) continue;
    const email = option.email.trim();
    if (email === "") continue;
    const key = accountLookupKey(option.harness, option.account);
    if (!names.has(key)) names.set(key, email);
  }
  return names;
}

/** Whether a group names both a non-empty `harness` and `account`, so a quota hint can match it. */
export function hasAccountGroup(group: readonly GroupDimension[]): boolean {
  let hasHarness = false;
  let hasAccount = false;
  for (const { dimension, value } of group) {
    if (dimension === "harness" && value !== "") hasHarness = true;
    if (dimension === "account" && value !== "") hasAccount = true;
    if (hasHarness && hasAccount) return true;
  }
  return false;
}

/** Whether a list of dimension names includes both `harness` and `account`. */
export function hasAccountDimensions(dimensions: readonly string[]): boolean {
  return dimensions.includes("harness") && dimensions.includes("account");
}

/**
 * Short human-readable fallback for a raw account identifier when no quota hint names an email:
 * preserves an email or short identifier as-is, and shortens longer opaque ids (such as UUIDs) to
 * their first 8 characters, matching Quota meters.
 */
export function shortAccountId(account: string): string {
  const trimmed = account.trim();
  if (trimmed === "") return "unknown";
  if (trimmed.includes("@") || trimmed.length <= SHORT_ACCOUNT_LENGTH) return trimmed;
  return trimmed.slice(0, SHORT_ACCOUNT_LENGTH);
}

interface ResolvedAccount {
  readonly label: string;
  /** Whether `label` is a self-identifying display name (email) rather than a raw or short id. */
  readonly isDisplayName: boolean;
}

function resolveAccount(
  account: string,
  harness: string | null,
  accountNames: AccountDisplayNames,
): ResolvedAccount {
  const matched = accountNames.get(accountLookupKey(harness ?? "", account));
  if (matched !== undefined) return { label: matched, isDisplayName: true };
  const trimmed = account.trim();
  if (trimmed.includes("@")) return { label: trimmed, isDisplayName: true };
  return { label: shortAccountId(account), isDisplayName: false };
}

/** Distinguish accounts sharing an email or short ID within one harness, even across alert windows. */
export function distinctAccountNames(
  groups: ReadonlyArray<readonly GroupDimension[]>,
  names: AccountDisplayNames,
): AccountDisplayNames {
  const byLabel = new Map<string, Map<string, string>>();
  for (const group of groups) {
    const harness = uniqueGroupHarness(group) ?? "";
    for (const { dimension, value } of group) {
      if (dimension !== "account" || value === "") continue;
      const { label } = resolveAccount(value, harness, names);
      const key = accountLookupKey(harness, label);
      const accounts = byLabel.get(key) ?? new Map<string, string>();
      accounts.set(accountLookupKey(harness, value), value);
      byLabel.set(key, accounts);
    }
  }
  const distinct = new Map(names);
  for (const accounts of byLabel.values()) {
    if (accounts.size < 2) continue;
    // Keep long IDs compact unless even the prefix and suffix coincide.
    const labels = new Map<string, string>();
    for (const [key, id] of accounts) {
      labels.set(
        key,
        id.length <= SHORT_ACCOUNT_LENGTH + 4
          ? id
          : `${id.slice(0, SHORT_ACCOUNT_LENGTH)}…${id.slice(-4)}`,
      );
    }
    const hasCollision = new Set(labels.values()).size !== labels.size;
    for (const [key, id] of hasCollision ? accounts : labels) {
      const email = names.get(key);
      distinct.set(key, email === undefined ? id : `${email} · ${id}`);
    }
  }
  return distinct;
}

/** The one harness named by `group`, or null when absent or ambiguous. */
export function uniqueGroupHarness(group: readonly GroupDimension[]): string | null {
  let found: string | null = null;
  for (const { dimension, value } of group) {
    if (dimension !== "harness" || value === "") continue;
    if (found === null) found = value;
    else if (found !== value) return null;
  }
  return found;
}

/**
 * Formats a single dimension value for display where the dimension name is already shown (such as
 * a table column or chart header). Known harnesses take their friendly name, and `account` resolves
 * via `accountNames` only when `harness` also matches, falling back to a short identifier.
 */
export function formatDimensionValue(
  dimension: string,
  value: string | null,
  {
    harness = null,
    accountNames = NO_ACCOUNT_NAMES,
  }: {
    readonly harness?: string | null;
    readonly accountNames?: AccountDisplayNames;
  } = {},
): string {
  if (value === null) return NO_VALUE;
  if (dimension === "harness") return harnessName(value);
  if (dimension === "window") return windowLabel(value);
  if (dimension === "model") return modelName(value);
  if (dimension === "subagent_type") return subagentTypeName(value);
  if (dimension === "tool" && value.startsWith("mcp__")) {
    const [, server, ...parts] = value.split("__");
    const name = parts.join("__");
    if (server !== undefined && server !== "" && name !== "")
      return `${displayTag(name)} · ${server}`;
  }
  if (dimension === "account") return resolveAccount(value, harness, accountNames).label;
  return value;
}

/**
 * Formats positional dimension values (as metric series and preview rows carry them) for display,
 * resolving `account` via `accountNames` only when the same row carries a unique `harness`.
 */
export function formatDimensionTuple(
  dimensions: readonly string[],
  values: ReadonlyArray<string | null>,
  {
    accountNames = NO_ACCOUNT_NAMES,
    emptyLabel = "All",
  }: {
    readonly accountNames?: AccountDisplayNames;
    readonly emptyLabel?: string;
  } = {},
): string {
  if (values.length === 0) return emptyLabel;
  const harness = uniqueGroupHarness(
    dimensions.map((dimension, index) => ({ dimension, value: values[index] ?? "" })),
  );
  return values
    .map((value, index) => {
      const dimension = dimensions[index];
      if (dimension === undefined) return value ?? NO_VALUE;
      return formatDimensionValue(dimension, value, { harness, accountNames });
    })
    .join(", ");
}

/**
 * Formats a group's raw `dimension` and `value` pairs without humanizing harnesses or accounts,
 * for exact diagnostics (raw group facts and tooltips).
 */
export function formatRawGroupLabel(
  group: readonly GroupDimension[],
  {
    exclude = [],
    emptyLabel = "",
    separator = " ",
  }: Pick<FormatGroupOptions, "exclude" | "emptyLabel" | "separator"> = {},
): string {
  const kept =
    exclude.length === 0 ? group : group.filter(({ dimension }) => !exclude.includes(dimension));
  if (kept.length === 0) return emptyLabel;
  return kept.map(({ dimension, value }) => `${dimension}${separator}${value}`).join(", ");
}

/**
 * Formats a group's dimensions for people: known harnesses read by product name ("Claude Code"),
 * `account` resolves to its quota hint's email when both `account` and `harness` match (else a
 * short `account <prefix>` fallback), and other dimensions keep `<dimension><separator><value>`.
 */
export function formatGroupLabel(
  group: readonly GroupDimension[],
  {
    accountNames = NO_ACCOUNT_NAMES,
    exclude = [],
    emptyLabel = "",
    separator = " ",
  }: FormatGroupOptions = {},
): string {
  const kept =
    exclude.length === 0 ? group : group.filter(({ dimension }) => !exclude.includes(dimension));
  if (kept.length === 0) return emptyLabel;
  const harness = uniqueGroupHarness(group);
  return kept
    .map(({ dimension, value }) => {
      if (dimension === "harness") {
        return isHarness(value) ? harnessName(value) : `harness${separator}${value}`;
      }
      if (dimension === "account") {
        const resolved = resolveAccount(value, harness, accountNames);
        return resolved.isDisplayName ? resolved.label : `account${separator}${resolved.label}`;
      }
      if (dimension === "window") return `${windowLabel(value)} window`;
      return `${dimension}${separator}${formatDimensionValue(dimension, value)}`;
    })
    .join(", ");
}

/** Give each group a distinct name in the legend and in the options passed to ECharts. */
export function distinctGroupSeries(series: TimeSeriesData["series"]): TimeSeriesData["series"] {
  const names = numberedNames(series);
  if (names.size === 0) return series;
  return series.map((line) => ({ ...line, name: names.get(line.id) ?? line.name }));
}

/**
 * Replaces each series' display `name` in `data` with a human-readable group label derived from
 * `response.dimensions` and each series' raw values, preserving every series `id`.
 */
export function formatMetricGroupNames(
  data: TimeSeriesData,
  response: Pick<MetricResponseOutput, "dimensions" | "series">,
  accountNames: AccountDisplayNames,
): TimeSeriesData {
  const series = data.series.map((line, index) => {
    const source = response.series[index];
    if (source === undefined) return line;
    return {
      ...line,
      name: formatDimensionTuple(response.dimensions, source.dimensions, {
        accountNames,
        emptyLabel: "All",
      }),
    };
  });
  return { ...data, series: distinctGroupSeries(series) };
}
