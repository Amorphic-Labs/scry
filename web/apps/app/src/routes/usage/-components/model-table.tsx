import { BillingKindsTip } from "#/components/billing-kinds-tip";
import { Delta } from "#/components/charts/delta";
import { NO_VALUE, formatCount, formatMoney, formatValue } from "#/components/charts/format";
import { changeShare } from "#/components/report/report-kit";
import { ModelSessions } from "#/components/model-sessions";
import { InfoTip } from "#/components/ui/info-tip";
import { InlineSkeleton } from "#/components/ui/skeleton";
import {
  PHONE_HIDDEN,
  SkeletonRows,
  SortableHeader,
  ColumnCell,
  sortedRows,
  useColumnSort,
} from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import { TruncatedText } from "#/components/ui/truncated-text";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { Table, TableBody, TableCell, TableRow, magnitudeColor } from "#/components/ui/table";
import { basisAmount, useSpendBasis } from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { useIsPhone } from "#/lib/breakpoints";
import { SplitChange } from "./split-change";
import { SplitSpend } from "./split-spend";
import { standingSpend } from "./standings";
import type { ModelStanding } from "./standings";
import { modelName } from "#/lib/model-name";
import type { ModelMetricId } from "./usage-queries";
import { CHART_MODEL_COUNT } from "./usage-data";
import type { PositionStyle, WidthStyle } from "#/lib/css-var-style";
import { seriesColor } from "#/components/charts/palette";
import { useChartTheme } from "#/components/charts/use-chart-theme";

type ModelColumnKey = "model" | "calls" | "tokens" | "cacheHit" | "price" | "change" | "spend";

// One table for every model fact (web/DESIGN.md "Charts"): the models' new tokens, their change
// and price against volume ride in the columns, so no second board repeats the models.
const MODEL_COLUMNS = [
  { key: "model", label: "Model", isNumeric: false, className: "" },
  { key: "calls", label: "Calls", isNumeric: true, className: "@max-3xl:hidden" },
  {
    key: "tokens",
    label: "New tokens",
    isNumeric: true,
    className: PHONE_HIDDEN,
    info: (
      <InfoTip label="About new tokens">
        Output, uncached input and cache writes; the tick marks the compared period, and the bar's
        tooltip gives the change. Cache reads count in Cache hit.
      </InfoTip>
    ),
  },
  { key: "cacheHit", label: "Cache hit", isNumeric: true, className: "@max-3xl:hidden" },
  {
    key: "price",
    label: "$ per M new",
    isNumeric: false,
    // A large cost change needs room for the amount and the percentage. Keep the unit
    // price for panels wide enough to show both and still leave the token bar readable.
    className: "w-40 @max-4xl:hidden",
    info: (
      <InfoTip label="About price per million new tokens">
        Every billing kind valued at API prices, per million new tokens, on one log scale: a rate,
        not money spent.
      </InfoTip>
    ),
  },
  // Reserve the amount and percent while the compared period loads beside the current one.
  { key: "change", label: "Change", isNumeric: true, className: "sm:min-w-28" },
  {
    key: "spend",
    label: "Cost",
    isNumeric: true,
    className: "",
    info: <BillingKindsTip />,
  },
] as const satisfies ReadonlyArray<Column<ModelColumnKey>>;

/** A row's value in `key`'s column, which the column sorts by, its money toward `basis`. */
function sortValue(
  row: ModelStanding,
  key: ModelColumnKey,
  basis: SpendBasis,
): number | string | null {
  switch (key) {
    // An unknown model sorts as the empty string, beside the named ones, not last as a missing
    // value does.
    case "model":
      return row.model ?? "";
    case "change": {
      const current = standingSpend(row, basis);
      const previous = row.previous === null ? null : standingSpend(row.previous, basis);
      return current === null || previous === null || previous === 0 ? null : current - previous;
    }
    case "calls":
      return row.calls;
    case "tokens":
      return row.newTokens;
    case "cacheHit":
      return row.cacheHit;
    case "price":
      return row.usdPerMillion;
    case "spend":
      return standingSpend(row, basis);
    default: {
      const unknown: never = key;
      throw new Error(`cannot sort models by ${String(unknown)}`);
    }
  }
}

/** Where a value falls on a log scale from `min` to `max`, 0 to 1. */
function logShare(value: number, min: number, max: number): number {
  if (value <= 0 || max <= min) return 0;
  return Math.min(1, Math.max(0, Math.log(value / min) / Math.log(max / min)));
}

interface ModelTableProps {
  /** Keep the chart's shades when the reader sorts the table by another column. */
  colors: ReadonlyMap<string, string>;
  /** The model chart's measure, cost by default. */
  metric: ModelMetricId;
  rows: readonly ModelStanding[];
  isPending: boolean;
  /** Home supplied the current values while the previous period is still loading. */
  isComparisonPending: boolean;
  /** The compared period's name, such as "Previous period", or null with comparison off. */
  comparedName: string | null;
  /**
   * What a change from nothing reads when scry holds no line before the compared period's end,
   * such as "no data before Oct 13"; null when it holds one, and the change is its amount alone.
   */
  newLabel: string | null;
}

/** A token bar's width and its model's colour. */
interface BarStyle extends WidthStyle {
  "--fill": string;
}

/**
 * Every model under its harness, largest first on the selected measure: calls, new tokens as
 * a bar with the compared period's tick and its change, cache hit, price per million new tokens on
 * one log scale, the change in cost, and the cost. A named model links to Sessions filtered by model and harness.
 */
export function ModelTable({
  colors,
  metric,
  rows,
  isPending,
  isComparisonPending,
  comparedName,
  newLabel,
}: ModelTableProps) {
  const theme = useChartTheme();
  const basis = useSpendBasis();
  const isPhone = useIsPhone();
  // Keep the ranked column visible even on a phone. Calls or tokens take the cost change's place.
  const columns = MODEL_COLUMNS.filter(
    (column) => comparedName !== null || column.key !== "change",
  ).map((column) => {
    // On phones the name can truncate, so the selected value and Cost both fit. Wider
    // tables put the extra room into the token bars.
    if (column.key === "tokens") {
      return {
        ...column,
        isFill: !isPhone,
        className:
          metric === "tokens"
            ? "max-[360px]:leading-3 max-[360px]:whitespace-normal"
            : column.className,
      };
    }
    if (column.key === metric) return { ...column, className: "" };
    if (column.key === "change" && metric !== "spend")
      return { ...column, className: `${column.className} ${PHONE_HIDDEN}` };
    return column;
  });
  const { sort, headerSort } = useColumnSort<ModelColumnKey>({
    initial: { key: metric, direction: "descending" },
    columns,
  });
  const sorted = sortedRows(rows, (row) => sortValue(row, sort.key, basis), sort.direction);
  const maxTokens = Math.max(
    1,
    ...rows.flatMap((row) => [
      row.newTokens,
      comparedName === null ? 0 : (row.previous?.newTokens ?? 0),
    ]),
  );
  // Cost, the table's one tinted column, tints by size (web/DESIGN.md
  // "Colour"); the bars carry New tokens and price.
  const maxCost = Math.max(0, ...rows.map((row) => standingSpend(row, basis) ?? 0));
  const prices = rows.flatMap((row) => (row.usdPerMillion === null ? [] : [row.usdPerMillion]));
  const minPrice = Math.min(...prices) * 0.7;
  const maxPrice = Math.max(...prices) * 1.3;
  // With no rows the chart above already names why; a bare header would add nothing.
  if (!isPending && rows.length === 0) return null;
  const missingChange = isComparisonPending ? (
    <InlineSkeleton aria-hidden="true" className="h-3 w-20 max-sm:w-12" />
  ) : (
    NO_VALUE
  );
  return (
    <Table
      variant="ruled"
      scroll="page"
      density="responsive"
      aria-busy={isPending || isComparisonPending || undefined}
    >
      <SortableHeader columns={columns} headerSort={headerSort} />
      <TableBody>
        {isPending ? (
          // The charted models and one more, as a typical install lists.
          <SkeletonRows columns={columns} count={CHART_MODEL_COUNT + 1} />
        ) : (
          sorted.map((row) => {
            const previous = comparedName === null ? null : row.previous;
            const previousAmounts = previous?.amounts ?? null;
            const before = previous?.newTokens ?? null;
            const tokenChange =
              before === null ? null : (changeShare(before, row.newTokens) ?? "new");
            const barText = `${formatCount(row.newTokens)} new tokens${before === null || comparedName === null ? "" : `, ${formatCount(before)} in the ${comparedName.toLowerCase()} (${tokenChange ?? ""})`}`;
            const tokenBar: BarStyle = {
              "--w": `${String((row.newTokens / maxTokens) * 100)}%`,
              "--fill":
                colors.get(row.model ?? "") ?? seriesColor("model", row.model ?? "", 0, theme),
            };
            const beforeTick: PositionStyle = {
              "--x": `${String(((before ?? 0) / maxTokens) * 100)}%`,
            };
            const priceMark: PositionStyle = {
              "--x": `${String(row.usdPerMillion === null ? 0 : logShare(row.usdPerMillion, minPrice, maxPrice) * 100)}%`,
            };
            return (
              <TableRow key={row.id} tabIndex={-1}>
                <TableCell>
                  <ModelSessions model={row.model} harness={row.harness} opensOnRowFocus={false} />
                </TableCell>
                <ColumnCell columns={columns} column="calls" variant="numeric">
                  {formatCount(row.calls)}
                </ColumnCell>
                <ColumnCell columns={columns} column="tokens" variant="chart">
                  <span className="flex items-center justify-end gap-3 tabular-nums">
                    {/* The tick shows the change; its number waits in the bar's tooltip, so the row stays calm. */}
                    <TruncatedText
                      className="relative h-3 flex-1 overflow-visible max-sm:hidden"
                      tip={barText}
                      render={
                        <span
                          // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the bar is drawn in spans, which have no source for an <img>; role=img makes it one picture with a name
                          role="img"
                          aria-label={barText}
                        />
                      }
                    >
                      {/* Each row's bar in its model's creator colour, as the panels above draw it. */}
                      <span
                        className="absolute inset-y-0.5 left-0 w-(--w) bg-(--fill)"
                        style={tokenBar}
                      />
                      {before !== null && before > 0 && (
                        <span
                          className="absolute -inset-y-0.5 left-(--x) w-0.5 -translate-x-1/2 bg-foreground"
                          style={beforeTick}
                        />
                      )}
                    </TruncatedText>
                    <span className="w-11 text-right text-foreground">
                      {formatCount(row.newTokens)}
                    </span>
                  </span>
                </ColumnCell>
                <ColumnCell columns={columns} column="cacheHit" variant="numeric">
                  {row.cacheHit === null ? NO_VALUE : formatValue(row.cacheHit, "percent")}
                </ColumnCell>
                <ColumnCell columns={columns} column="price" variant="chart">
                  {row.usdPerMillion === null ? (
                    <span className="text-muted-foreground">{NO_VALUE}</span>
                  ) : (
                    <span className="flex items-center gap-3">
                      <TruncatedText
                        className="relative h-3 flex-1 overflow-visible"
                        tip={
                          <>
                            <CardTitle>{modelName(row.model)}</CardTitle>
                            <CardRow name="Per million new tokens, at API prices">
                              {formatMoney(row.usdPerMillion)}
                            </CardRow>
                          </>
                        }
                      >
                        <span aria-hidden="true" className="relative block h-3">
                          <span className="absolute inset-x-0 top-1/2 h-px bg-grid" />
                          <span
                            className="absolute top-1/2 left-(--x) size-2 -translate-1/2 bg-foreground"
                            style={priceMark}
                          />
                        </span>
                      </TruncatedText>
                      <span className="w-14 text-right text-foreground tabular-nums">
                        {formatMoney(row.usdPerMillion)}
                      </span>
                    </span>
                  )}
                </ColumnCell>
                {comparedName !== null && (
                  <ColumnCell columns={columns} column="change" variant="numeric">
                    {row.amounts === null || previousAmounts === null ? (
                      missingChange
                    ) : (
                      <SplitChange
                        amounts={row.amounts}
                        previous={{ name: comparedName, amounts: previousAmounts }}
                      >
                        {/* A phone keeps only the dollars, the change that says why spend moved. */}
                        <Delta
                          value={basisAmount(row.amounts, basis)}
                          previous={basisAmount(previousAmounts, basis)}
                          unit="usd"
                          worse="up"
                          form="change"
                          newLabel={newLabel}
                          className="text-xs font-normal max-sm:[&_[data-slot=delta-percent]]:hidden"
                        />
                      </SplitChange>
                    )}
                  </ColumnCell>
                )}
                <ColumnCell
                  columns={columns}
                  column="spend"
                  variant="numeric"
                  tint={magnitudeColor(standingSpend(row, basis), maxCost)}
                >
                  {row.amounts === null ? (
                    <span className="text-muted-foreground">Unpriced</span>
                  ) : (
                    <SplitSpend
                      amounts={row.amounts}
                      previous={
                        previousAmounts === null || comparedName === null
                          ? null
                          : { name: comparedName, amounts: previousAmounts }
                      }
                      note={null}
                    />
                  )}
                </ColumnCell>
              </TableRow>
            );
          })
        )}
      </TableBody>
    </Table>
  );
}
