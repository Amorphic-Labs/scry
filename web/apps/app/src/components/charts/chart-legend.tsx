import { cn } from "cn";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { ModelMark, SeriesMark } from "#/components/ui/harness-logo";
import { Swatch } from "#/components/ui/swatch";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import type { ChartStyle } from "#/lib/appearance";
import type { MoneyKind } from "#/lib/billing";
import { isHarness } from "#/lib/harness";
import { NO_VALUE } from "./format";
import type { ChartUnit } from "./format";
import { dataSeriesId, presentValues, seriesValueText } from "./series";
import type { ChartSeries } from "./series";

/** How a legend row's swatch draws (`LegendEntry["swatch"]`). */
type SwatchShape = "square" | "line" | "dashed" | "band" | "logo" | "model";

/** One legend row: a series and the color its chart draws it in. */
export interface LegendEntry extends ChartSeries {
  readonly color: string;
  /** Built-in keys share no identity with an incoming model or group, even with the same name. */
  readonly role?: "total" | "previous" | "annotation";
  /**
   * Its swatch, when its chart draws it otherwise than its legend form's line or square: `dashed`
   * for a reference, a threshold or a p99 line, `square` for a stacked area, `band` for a shaded
   * span, and `logo` or `model` for a square before a harness's or a model maker's logo.
   */
  readonly swatch?: SwatchShape;
}

interface ChartLegendProps {
  entries: readonly LegendEntry[];
  /** Plot IDs the chart draws before the reader hides any of them. */
  plotted: ReadonlySet<string>;
  unit: ChartUnit;
  /**
   * The kind of money a `usd` legend's figures are, whose prefix they carry unless their entry
   * names its own; bare when neither does.
   */
  moneyKind: MoneyKind | undefined;
  /** The reader's legend style, or the key a hero chart always draws. */
  form: ChartStyle["legend"];
  /** The IDs of the series the reader hid, whose entries show unpressed. */
  hidden: ReadonlySet<string>;
}

interface EntryStats {
  /** The caller's overall value, or null when it passed none. */
  readonly overall: string | null;
  /** The largest bucket: one bucket's own value, so it holds for every kind of value. */
  readonly max: string;
}

function entryStats(
  entry: LegendEntry,
  unit: ChartUnit,
  moneyKind: MoneyKind | undefined,
): EntryStats {
  const format = (value: number) => seriesValueText(entry, value, { unit, moneyKind });
  const present = presentValues(entry.values);
  return {
    overall: entry.overall === undefined ? null : format(entry.overall),
    // A series without a value in the range was never measured there, so it has no largest one.
    max: present.length > 0 ? format(Math.max(...present)) : NO_VALUE,
  };
}

function LegendSwatch({ entry, shape }: { entry: LegendEntry; shape: SwatchShape }) {
  const { color } = entry;
  switch (shape) {
    case "square":
      return <Swatch color={color} />;
    case "line":
      return (
        <svg aria-hidden="true" viewBox="0 0 14 2" className="h-0.5 w-3.5 shrink-0">
          <rect width="14" height="2" fill={color} />
        </svg>
      );
    case "band":
      return (
        <svg aria-hidden="true" viewBox="0 0 14 8" className="h-2 w-3.5 shrink-0">
          <rect width="14" height="8" fill={color} />
        </svg>
      );
    case "model":
      return <ModelMark model={entry.id} color={color} />;
    case "logo":
      if (!isHarness(entry.id)) throw new Error(`cannot draw the logo of ${entry.id}`);
      return <SeriesMark color={color} logo={entry.id} />;
    case "dashed":
      return (
        <svg aria-hidden="true" viewBox="0 0 14 2" className="h-0.5 w-3.5 shrink-0">
          <path d="M0 1h4M7 1h4" stroke={color} strokeWidth="1.5" />
        </svg>
      );
    default: {
      const unknown: never = shape;
      throw new Error(`cannot draw swatch ${String(unknown)}`);
    }
  }
}

/** A row's swatch: the entry's own, else a line in a list or key, a square elsewhere. */
function legendSwatch(entry: LegendEntry, form: ChartLegendProps["form"]): SwatchShape {
  if (entry.swatch !== undefined) return entry.swatch;
  return form === "list" || form === "key" ? "line" : "square";
}

/** The swatch and label stay together, including when the value moves to the next line. */
function LegendLabel({
  entry,
  form,
  pressed,
}: {
  entry: LegendEntry;
  form: ChartLegendProps["form"];
  pressed: boolean | undefined;
}) {
  const className = cn("flex min-w-0 items-center", form === "table" ? "gap-2" : "gap-1.5");
  const content = (
    <>
      <span className="flex min-w-3.5 shrink-0 items-center justify-start">
        <LegendSwatch entry={entry} shape={legendSwatch(entry, form)} />
      </span>
      {form === "key" || form === "table" ? (
        <span className="wrap-anywhere">{entry.name}</span>
      ) : (
        <span className="min-w-0 truncate">{entry.name}</span>
      )}
    </>
  );
  if (pressed === undefined) return <span className={className}>{content}</span>;
  return (
    <button
      type="button"
      aria-pressed={pressed}
      className={cn(
        className,
        "-mx-1 cursor-pointer touch-manipulation rounded-sm px-1 text-left hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring active:opacity-70",
        form !== "table" && "after:absolute after:inset-0",
      )}
    >
      {content}
    </button>
  );
}

/** A legend figure, with what it's made of on hover and for screen readers when the entry says. */
function LegendValue({
  detail,
  className,
  children,
}: {
  detail: string | undefined;
  className?: string;
  children: string | null;
}) {
  if (detail === undefined) return <span className={className}>{children}</span>;
  return (
    <Tooltip>
      <TooltipTrigger render={<span className={cn(className, "relative cursor-default")} />}>
        {children}
        <span className="sr-only">, {detail}</span>
      </TooltipTrigger>
      <TooltipContent>{detail}</TooltipContent>
    </Tooltip>
  );
}

/** Keep a long key and its loading bars in the same columns, even on wide screens. */
export function keyLayout(count: number): string {
  return cn(
    "flex flex-wrap gap-x-4 pt-1",
    count > 1 && "max-sm:grid max-sm:grid-cols-2",
    // Overall values arrive separately from their series. Give each label a stable start.
    (count === 3 || count === 4) && "grid grid-cols-2 @2xl/key:grid-cols-4",
    count > 4 && "grid grid-cols-2 @4xl/key:grid-cols-4",
  );
}

/**
 * The legend under a chart, in the reader's chosen form: a muted key line of names and overall
 * values, which draws a reference series dashed; a table or a list with the overall value and max;
 * or a line of names with overall values beside end-of-line labels. Overall values are
 * the entries' own, never summed or averaged from their values; with none, no form shows one. One
 * series needs no legend, since the panel title names it.
 */
export function ChartLegend({ entries, plotted, unit, moneyKind, form, hidden }: ChartLegendProps) {
  // The key line shows even for one series, naming it and its value, so every chart keeps one
  // height and switching between figures moves nothing (web/DESIGN.md "Interactions").
  if (entries.length === 0 || (entries.length < 2 && form !== "key")) return null;
  const rows = entries.map((entry) => {
    const key =
      entry.role === "annotation"
        ? `annotation:${entry.id}`
        : (entry.role ?? dataSeriesId(entry.id));
    const id = plotted.has(key) ? key : undefined;
    const pressed = id === undefined ? undefined : !hidden.has(id);
    return {
      entry,
      key,
      id,
      label: <LegendLabel entry={entry} form={form} pressed={pressed} />,
      stats: entryStats(entry, unit, moneyKind),
    };
  });

  if (form === "table") {
    const hasOverall = rows.some(({ stats }) => stats.overall !== null);
    return (
      // Edge to edge in its panel, so its edge cells' own 20px padding sets the text edge.
      <div className="-mx-5 mt-2">
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Series</TableHead>
              {hasOverall && <TableHead className="w-22 text-right">Overall</TableHead>}
              <TableHead className="w-22 text-right">Max</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map(({ entry, key, id, label, stats }) => (
              <TableRow key={key} data-legend-id={id}>
                <TableCell>{label}</TableCell>
                {hasOverall && (
                  <TableCell className="text-right">
                    <LegendValue detail={entry.detail} className="tabular-nums">
                      {stats.overall}
                    </LegendValue>
                  </TableCell>
                )}
                <TableCell className="text-right">
                  <span className="tabular-nums">{stats.max}</span>
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </div>
    );
  }

  if (form === "key") {
    return (
      <ul className={cn(keyLayout(rows.length), "text-xs text-muted-foreground")}>
        {rows.map(({ entry, key, id, label, stats }) => (
          <li
            key={key}
            data-legend-id={id}
            className="relative flex min-h-6 min-w-0 items-center gap-1.5 max-sm:min-h-11 max-sm:flex-col max-sm:items-start max-sm:gap-0 max-sm:pt-1.5 pointer-coarse:min-h-11"
          >
            {label}
            {stats.overall !== null && (
              <LegendValue detail={entry.detail} className="text-fg-1 tabular-nums">
                {stats.overall}
              </LegendValue>
            )}
          </li>
        ))}
      </ul>
    );
  }

  return (
    <ul className="flex flex-wrap gap-x-4 pt-1 text-xs text-fg-1">
      {rows.map(({ entry, key, id, label, stats }) => (
        <li
          key={key}
          data-legend-id={id}
          className="relative flex min-h-6 min-w-0 items-center gap-1.5 pointer-coarse:min-h-11"
        >
          {label}
          {form === "list" && (
            <span className="text-muted-foreground tabular-nums">
              {stats.overall !== null && (
                <>
                  <LegendValue detail={entry.detail}>{`overall ${stats.overall}`}</LegendValue>
                  {" · "}
                </>
              )}
              max {stats.max}
            </span>
          )}
          {form === "labels" && stats.overall !== null && (
            <LegendValue detail={entry.detail} className="font-medium text-foreground tabular-nums">
              {stats.overall}
            </LegendValue>
          )}
        </li>
      ))}
    </ul>
  );
}
