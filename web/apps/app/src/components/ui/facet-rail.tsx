import { cn } from "cn";
import { TruncatedText } from "./truncated-text";
import { useState } from "react";
import { NO_VALUE, formatShare, formatValue } from "#/components/charts/format";
import { seriesColor } from "#/components/charts/palette";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import { Checkbox } from "./checkbox";
import { FacetsNote } from "./facets-note";
import { Skeleton } from "./skeleton";
import { Button } from "./button";
import type { Harness } from "#/lib/harness";
import { isHarness } from "#/lib/harness";
import { ModelMark, SeriesMark } from "./harness-logo";

/**
 * A facet value's color: its harness's, the model's series color, critical for failures, accent
 * for live, `ok` a 40% grey for done, `quiet` the faintest grey for a stopped value, else a grey
 * step.
 */
export type FacetTone = Harness | "model" | "critical" | "accent" | "ok" | "quiet" | "neutral";

/** One value of a facet, with how many rows carry it. */
export interface FacetValue {
  /** Unique within its group; passed back to `onToggle`. */
  readonly id: string;
  readonly label: string;
  /** A compact visible name; the complete label remains the accessible name. */
  readonly displayLabel?: string;
  /** Rows with this value under the other facets' filters; 0 shows the value muted. */
  readonly count: number;
  readonly isSelected: boolean;
  /** Defaults to neutral. */
  readonly tone?: FacetTone;
}

/** One facet, such as Harness or Model, and its values in display order. */
export interface FacetGroup {
  readonly id: string;
  readonly label: string;
  readonly values: readonly FacetValue[];
}

const TONE_FILLS = {
  "claude-code": "fill-claude",
  codex: "fill-codex",
  antigravity: "fill-antigravity",
  "grok-build": "fill-grok-build",
  critical: "fill-critical",
  accent: "fill-primary",
  ok: "fill-foreground/40",
  quiet: "fill-fg-3",
} as const satisfies Record<Exclude<FacetTone, "neutral" | "model">, string>;

// Neutral values step down through greys in order, so neighbors in the mix bar stay apart; the
// eighth and later share the faintest.
const NEUTRAL_FILLS = [
  "fill-foreground/60",
  "fill-foreground/42",
  "fill-foreground/30",
  "fill-foreground/22",
  "fill-foreground/16",
  "fill-foreground/12",
  "fill-foreground/9",
  "fill-foreground/8",
] as const;

/** The fill class for the value at `index` in its group; none for a model, filled by its color. */
function toneFill(tone: FacetTone | undefined, index: number): string | undefined {
  if (tone === "model") return undefined;
  if (tone !== undefined && tone !== "neutral") return TONE_FILLS[tone];
  return NEUTRAL_FILLS[Math.min(index, NEUTRAL_FILLS.length - 1)];
}

/** Values a facet lists before the rest fold behind its "Show all" button; a selected value always shows. */
const FACET_VALUE_LIMIT = 6;

interface FacetRailProps {
  groups: readonly FacetGroup[];
  /** Selects or deselects one value of one group. */
  onToggle: (groupId: string, valueId: string) => void;
  /** Deselects every value of a group. */
  onClear: (groupId: string) => void;
  /**
   * The counts' read: while `pending`, their places hold skeletons, so the rail shifts nothing when
   * they land; on `error`, a dash for each, never a false zero, under one quiet line saying so.
   * `success` when absent.
   */
  countsStatus?: "pending" | "error" | "success";
}

/**
 * Facet groups for a list: each a mix bar of its values, then a checkbox row per value; past
 * `FACET_VALUE_LIMIT` values, the rest fold behind a "Show all" button, but a selected value
 * always lists.
 */
export function FacetRail({ groups, onToggle, onClear, countsStatus = "success" }: FacetRailProps) {
  const isFailed = countsStatus === "error";
  const [expandedIds, setExpandedIds] = useState<ReadonlySet<string>>(new Set());
  const theme = useChartTheme();
  function mark(value: FacetValue, index: number) {
    if (value.tone === "model") {
      return <ModelMark model={value.id} color={seriesColor("model", value.id, index, theme)} />;
    }
    if (value.tone !== undefined && isHarness(value.tone)) {
      return <SeriesMark color={theme.harnesses[value.tone]} logo={value.tone} />;
    }
    return (
      <svg aria-hidden="true" viewBox="0 0 4 4" className="size-2 shrink-0">
        <rect width={4} height={4} rx={1} className={toneFill(value.tone, index)} />
      </svg>
    );
  }
  const modelFill = (value: FacetValue, index: number) =>
    value.tone === "model" ? seriesColor("model", value.id, index, theme) : undefined;
  return (
    <div className="flex flex-col gap-3">
      {isFailed && <FacetsNote>Counts didn&apos;t load</FacetsNote>}
      {groups.map((group) => {
        // Compute every segment's start in one pass, including the folded values.
        const offsets: number[] = [];
        let total = 0;
        for (const value of group.values) {
          offsets.push(total);
          total += value.count;
        }
        const isExpanded = expandedIds.has(group.id);
        const hasFoldable = group.values
          .slice(FACET_VALUE_LIMIT)
          .some((value) => !value.isSelected);
        return (
          <section key={group.id} aria-label={group.label} className="flex flex-col gap-0.5">
            <div className="flex h-7 items-center pr-4 pl-5 text-xs font-medium text-muted-foreground">
              {group.label}
              {group.values.some((value) => value.isSelected) && (
                <Button
                  variant="ghost"
                  size="xs"
                  className="ml-auto"
                  aria-label={`Clear ${group.label}`}
                  onClick={() => {
                    onClear(group.id);
                  }}
                >
                  Clear
                </Button>
              )}
            </div>
            {/* An SVG sizes each segment by its count without inline styles; strokes in the
                panel color cut the 2px gaps between segments and trim the 6px box to a 4px bar. */}
            <svg
              aria-hidden="true"
              viewBox={`0 0 ${Math.max(total, 1)} 1`}
              preserveAspectRatio="none"
              className="mx-5 mb-1.5 block h-1.5 w-[calc(100%-2.5rem)]"
            >
              {group.values.map((value, index) => (
                <rect
                  key={value.id}
                  x={offsets[index]}
                  width={value.count}
                  height={1}
                  strokeWidth={2}
                  vectorEffect="non-scaling-stroke"
                  fill={modelFill(value, index)}
                  className={cn(
                    "stroke-rail in-data-[slot=popover-content]:stroke-popover",
                    toneFill(value.tone, index),
                  )}
                />
              ))}
            </svg>
            {group.values.map((value, index) =>
              !isExpanded && index >= FACET_VALUE_LIMIT && !value.isSelected ? null : (
                <label
                  key={value.id}
                  className={cn(
                    "mx-3 flex min-h-7 cursor-pointer items-center gap-2 rounded-sm px-2 text-sm text-fg-1 hover:text-foreground has-checked:text-foreground",
                    "hover:bg-rail-hover in-data-[slot=popover-content]:hover:bg-pop-hover has-checked:bg-rail-active has-focus-visible:outline-2 has-focus-visible:-outline-offset-2 has-focus-visible:outline-ring pointer-coarse:min-h-11",
                    value.tone === "model" && "py-1",
                    // The label stays legible at zero: a selected value has to be found to clear it.
                    value.count === 0 && "text-muted-foreground",
                  )}
                >
                  {mark(value, index)}
                  <TruncatedText
                    {...(value.displayLabel === undefined ? {} : { tip: value.label })}
                    {...(value.tone === "model" && value.id !== ""
                      ? {
                          tip: value.id,
                          className: "line-clamp-2 text-balance leading-4 whitespace-normal",
                        }
                      : {})}
                  >
                    {value.displayLabel ?? value.label}
                  </TruncatedText>
                  {countsStatus === "pending" ? (
                    <Skeleton aria-hidden="true" className="ml-auto h-3 w-12" />
                  ) : (
                    <>
                      <span
                        className={cn(
                          "ml-auto text-xs tabular-nums",
                          value.count === 0 || isFailed ? "text-fg-3" : "text-fg-1",
                        )}
                      >
                        {isFailed ? NO_VALUE : formatValue(value.count, "count")}
                      </span>
                      <span className="w-7 text-right text-2xs text-fg-3 tabular-nums">
                        {!isFailed && value.count > 0 && formatShare(value.count / total)}
                      </span>
                    </>
                  )}
                  <Checkbox
                    className="cursor-pointer border-none opacity-0 checked:bg-transparent checked:opacity-100 checked:after:h-1.5 checked:after:w-2.5 checked:after:border-primary focus-visible:outline-none"
                    aria-label={value.label}
                    checked={value.isSelected}
                    onChange={() => onToggle(group.id, value.id)}
                  />
                </label>
              ),
            )}
            {hasFoldable && (
              <Button
                variant="ghost"
                size="xs"
                className="mx-3 mt-1"
                aria-expanded={isExpanded}
                onClick={() => {
                  setExpandedIds((previous) => {
                    const next = new Set(previous);
                    if (isExpanded) next.delete(group.id);
                    else next.add(group.id);
                    return next;
                  });
                }}
              >
                {isExpanded
                  ? "Show fewer"
                  : `Show all ${formatValue(group.values.length, "count")}`}
              </Button>
            )}
          </section>
        );
      })}
    </div>
  );
}
