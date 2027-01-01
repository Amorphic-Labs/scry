import { cn } from "cn";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import { Fragment, useId, useState } from "react";
import type { CSSProperties, ComponentProps, KeyboardEvent, ReactNode } from "react";
import { Button } from "#/components/ui/button";
import { PopoverClose } from "#/components/ui/popover";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { ResetSlot, ResetSlotProvider } from "#/components/ui/reset-view";
import { PanelError } from "#/components/ui/panel-error";
import { Skeleton } from "#/components/ui/skeleton";
import { Delta } from "./delta";
import { FigureNumber } from "./figure-number";
import {
  METRIC_LABEL_CLASS,
  METRIC_READING_CLASS,
  METRIC_TILE_CLASS,
  MetricTileRow,
  TREND_CLASS,
} from "./metric-tile";
import type { FigureWarning } from "./metric-tile";
import { NO_VALUE, formatCompactMoney, formatValue } from "./format";
import type { ChartUnit } from "./format";
import { Spark } from "./spark";
import { MONEY_SYMBOLS } from "#/lib/billing";
import type { MoneyKind } from "#/lib/billing";

interface FigureBase {
  readonly id: string;
  readonly label: string;
  readonly unit: ChartUnit;
  /** A money figure's kind, whose prefix (`≈` plan value, `?` billing unknown) leads its value. */
  readonly moneyKind?: MoneyKind;
  /**
   * A caveat that holds now, in plain words, with its action, such as unpriced calls that Spent
   * leaves out and a link that adds a price: a warning icon after the info icon (`WarningTip`).
   */
  readonly warning?: FigureWarning;
  /**
   * What the figure means and why it reads as it does, such as a definition or a caveat, behind
   * the figure's info button.
   */
  readonly info?: ReactNode;
}

/** A figure whose value hasn't loaded: its label over a skeleton. */
interface PendingFigure extends FigureBase {
  readonly status: "pending";
  /** Reserves the note line the loaded figure shows, such as Spend's largest part, so nothing jumps. */
  readonly hasNote?: boolean;
}

/** A figure no source covers in the range, which reads `NO_VALUE` and names why. */
interface UncoveredFigure extends FigureBase {
  readonly status: "uncovered";
  /**
   * The one line under the dash: why no value exists, or where to find it, such as "By model in
   * the chart" or "No cache reads reported in the last 24 hours".
   */
  readonly gap: string;
}

/** A figure with its value, how it moved against the compared period, and its trend. */
interface MeasuredFigure extends FigureBase {
  readonly status: "measured";
  readonly value: number;
  /** The compared period's value, or null when nothing is compared. */
  readonly previous: number | null;
  /** The direction of change that needs a look, such as "up" for spend; null when neither does. */
  readonly worse: ComponentProps<typeof Delta>["worse"];
  /**
   * How the change reads, which the page picks: `change` for the amount and then the percent
   * ("+$46.12 18.1%"), `percent` for the percent alone ("▲18.1%"), `absolute` for the amount alone
   * ("+120 ms"). A share moves in points ("−2.1 pts") in every form.
   */
  readonly changeForm: ComponentProps<typeof Delta>["form"];
  /**
   * What a change from nothing reads: "no data before Oct 13", or with null its amount alone;
   * "new" when absent.
   */
  readonly newLabel?: string | null;
  /** The figure's history, drawn small beside it. */
  readonly trend: Omit<ComponentProps<typeof Spark>, "className">;
  /**
   * One short note, such as Spend's largest billing kind ("42% Extra usage"): after the value in
   * place of a change, or beside the label when a change takes that room.
   */
  readonly note?: string;
  /** What the value leaves out of the range, each named once; empty when every source covers it. */
  readonly gaps: readonly FigureGap[];
}

/** A source a figure's value lacks for part of the range. */
export interface FigureGap {
  /** What is missing, such as "No Codex data after Oct 30, 14:00". */
  readonly reason: string;
  /** Fetches the missing source again, drawn as a Retry beside the reason, such as after a failed load. */
  readonly onRetry?: () => void;
  /** Opens the list of what is missing, drawn as Show list beside the reason. */
  readonly onShow?: () => void;
}

/** One headline figure, in the state its data is in. */
export type Figure = PendingFigure | UncoveredFigure | MeasuredFigure;

/**
 * A failed refresh: the figures keep their last good values and changes, muted, and the error line
 * names the time they're from once.
 */
interface FigureTabsError {
  readonly message: string;
  readonly detail?: string | null;
  /** When the values still shown were fetched, formatted for the reader, such as "12:04". */
  readonly lastGoodTime: string;
  readonly onRetry: () => void;
}

interface FigureTabsBase {
  /** The tab list's accessible name, such as "Usage figures". */
  label: string;
  figures: readonly Figure[];
  selectedId: string;
  onSelect: (id: string) => void;
  /** Set when the last refresh failed; the figures shown are from the last good one. */
  error?: FigureTabsError;
  /** The selected figure's chart, such as a `TimeSeriesChart` of size `hero`. */
  children: ReactNode;
}

/**
 * The figures' title row: `header`, such as the page's figure controls, after the figure menu, a
 * token naming the selected figure; or `renderHeader`'s row, which places that menu among its own
 * tokens, or leaves it out where another token leads the row, as Latency's measure does.
 */
type FigureTabsHeader =
  | { header?: ReactNode; renderHeader?: never }
  | { renderHeader: (figureMenu: ReactNode) => ReactNode; header?: never };

type FigureTabsProps = FigureTabsBase & FigureTabsHeader;

/** A figure's value in its unit; spend is compact past $10,000, as tables and tooltips aren't. */
function FigureValue({
  value,
  unit,
  moneyKind = "spent",
  isStale,
}: {
  value: number;
  unit: ChartUnit;
  moneyKind?: MoneyKind | undefined;
  isStale: boolean;
}) {
  const text =
    unit === "usd"
      ? `${MONEY_SYMBOLS[moneyKind]}${formatCompactMoney(value)}`
      : formatValue(value, unit);
  return <FigureNumber text={text} isStale={isStale} />;
}

/** The tab an arrow, Home or End key moves to, wrapping at the ends; null for any other key. */
function nextTabIndex(key: string, current: number, count: number): number | null {
  switch (key) {
    case "ArrowRight":
      return (current + 1) % count;
    case "ArrowLeft":
      return (current - 1 + count) % count;
    case "Home":
      return 0;
    case "End":
      return count - 1;
    default:
      return null;
  }
}

// A percentage's trend spans at least 10 points, so a 1.5-point wobble doesn't fill the spark.
const PERCENT_SPAN_MIN = 10;

/** A figure's one short note, cut short with an ellipsis and whole on hover. */
function FigureNote({ note }: { note: string }) {
  return (
    <span
      data-slot="figure-note"
      className="min-w-0 truncate text-xs/4.5 font-normal text-muted-foreground"
      title={note}
    >
      {note}
    </span>
  );
}

/** One tab's value, move and note, in the figure's state. */
function FigureReading({ figure, isStale }: { figure: Figure; isStale: boolean }) {
  switch (figure.status) {
    case "pending":
      return <Skeleton className="my-0.5 h-6.5 w-24 max-sm:mb-5" />;
    case "uncovered":
      return (
        <>
          <span className="text-2xl/7.5 font-medium text-muted-foreground">{NO_VALUE}</span>
          {/* Wraps rather than truncates: the reason is the state's one fact. */}
          <span className="text-xs text-muted-foreground">{figure.gap}</span>
        </>
      );
    case "measured": {
      return (
        <>
          {/* On phones the change sits below the reading, keeping two figures side by side. */}
          <span data-slot="metric-value" className={cn(METRIC_READING_CLASS, "max-sm:min-h-12")}>
            <FigureValue
              value={figure.value}
              unit={figure.unit}
              moneyKind={figure.moneyKind}
              isStale={isStale}
            />
            {figure.previous !== null && (
              <Delta
                className="text-xs/4.5"
                value={figure.value}
                previous={figure.previous}
                unit={figure.unit}
                worse={figure.worse}
                form={figure.changeForm}
                newLabel={figure.newLabel}
                isStale={isStale}
              />
            )}
            {figure.previous === null && figure.note !== undefined && (
              <FigureNote note={figure.note} />
            )}
          </span>
        </>
      );
    }
    default: {
      const unknown: never = figure;
      throw new Error(`cannot render figure ${JSON.stringify(unknown)}`);
    }
  }
}

/** A tile's trend under its reading; an uncovered figure keeps the room empty. */
function FigureTrend({ figure }: { figure: Figure }) {
  return (
    // The slot holds its place while the trend loads, so the tile never moves when it draws.
    <span data-slot="metric-trend" className={TREND_CLASS}>
      {figure.status === "pending" && <Skeleton className="size-full" />}
      {figure.status === "measured" && (
        // A figure's trend is its measure, so cobalt on every page (web/DESIGN.md "Charts").
        <Spark
          {...figure.trend}
          colorBy="accent"
          {...(figure.unit === "percent" ? { minSpan: PERCENT_SPAN_MIN } : {})}
          isFlush
          className="size-full"
        />
      )}
    </span>
  );
}

/** Whether `figure`'s note sits in its label row, after the icons: a change takes the value row. */
function hasLabelNote(figure: Figure): boolean {
  return figure.status === "measured" && figure.previous !== null && figure.note !== undefined;
}

/** The reasons `figure`'s value leaves part of the range out, each named once. */
function gapReasons(figure: Figure): string[] {
  return figure.status === "measured" ? figure.gaps.map((gap) => gap.reason) : [];
}

/** `figure`'s caveats that hold now, its gaps and its `warning`, as one message and action. */
function warningOf(figure: Figure): FigureWarning | null {
  const messages = [
    ...gapReasons(figure),
    ...(figure.warning === undefined ? [] : [figure.warning.message]),
  ];
  if (messages.length === 0) return null;
  const gaps = figure.status === "measured" ? figure.gaps : [];
  const onRetry = gaps.find((gap) => gap.onRetry !== undefined)?.onRetry;
  const onShow = gaps.find((gap) => gap.onShow !== undefined)?.onShow;
  const action =
    figure.warning?.action ??
    (onRetry === undefined && onShow === undefined ? undefined : (
      <>
        {onShow !== undefined && (
          <PopoverClose render={<Button size="xs">Show list</Button>} onClick={onShow} />
        )}
        {onRetry !== undefined && (
          <Button size="xs" onClick={onRetry}>
            Retry
          </Button>
        )}
      </>
    ));
  return { message: messages.join(" "), ...(action === undefined ? {} : { action }) };
}

/** The anchor name joining a figure's info button to the room its label row keeps. */
interface InfoAnchorStyle extends CSSProperties {
  "--figure-info": string;
}

/**
 * A span that carries a figure's info anchor name: the room its label row keeps, or the info
 * button's wrapper laid over that room.
 */
function InfoAnchorSpan({
  anchor,
  className,
  children,
}: {
  anchor: string;
  className: string;
  children?: ReactNode;
}) {
  const anchorStyle: InfoAnchorStyle = { "--figure-info": anchor };
  return (
    <span className={className} style={anchorStyle}>
      {children}
    </span>
  );
}

/**
 * A page's headline figures as tabs over the selected one's chart (web/DESIGN.md "Charts"):
 * each figure with its delta, red only when the move is bad, its trend, which the selected tab
 * drops because the chart below draws it, and at most one short line. Each figure's info button,
 * at its label row's end, holds its definitions and caveats. A figure missing a source for part of
 * the range tells screen readers so, its info button lists the gap, and the panel names it once;
 * after a failed refresh the values and changes stay, muted, under one error line with their time.
 * Arrow keys, Home and End move the selection.
 */
export function FigureTabs({
  label,
  figures,
  selectedId,
  onSelect,
  header,
  renderHeader,
  error,
  children,
}: FigureTabsProps) {
  const baseId = useId();
  const tabId = (id: string) => `${baseId}-tab-${id}`;
  const panelId = `${baseId}-panel`;
  const labelId = (id: string) => `${baseId}-label-${id}`;

  const handleKeyDown = (event: KeyboardEvent<HTMLButtonElement>) => {
    const current = figures.findIndex((figure) => figure.id === selectedId);
    const next = nextTabIndex(event.key, current, figures.length);
    const figure = next === null ? undefined : figures[next];
    if (figure === undefined) return;
    event.preventDefault();
    onSelect(figure.id);
    document.getElementById(tabId(figure.id))?.focus();
  };

  const selectedLabel = figures.find((figure) => figure.id === selectedId)?.label;
  const figureMenu = (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          // Its text on the section's 20px edge: back by the menu's 10px padding.
          <Button
            variant="menu"
            className="-ml-2.5"
            aria-label={selectedLabel ?? "Choose figure"}
          />
        }
      >
        <span className="text-foreground">{selectedLabel}</span>
        <ChevronDownIcon aria-hidden="true" data-icon="inline-end" />
      </DropdownMenuTrigger>
      <DropdownMenuContent>
        <DropdownMenuRadioGroup
          value={selectedId}
          onValueChange={(id) => {
            if (typeof id === "string" && figures.some((figure) => figure.id === id)) onSelect(id);
          }}
        >
          {figures.map((figure) => (
            <DropdownMenuRadioItem key={figure.id} value={figure.id}>
              {figure.label}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );

  // useId's characters are valid in a CSS name, and the index keeps a figure id out of it.
  const infoAnchor = (index: number) => `--figure-info${baseId}-${String(index)}`;
  const [resetSlot, setResetSlot] = useState<HTMLElement | null>(null);
  const tiles = figures.map((figure) => ({ figure, warning: warningOf(figure) }));
  return (
    <div className="relative min-w-0 overflow-hidden bg-card">
      {(header !== undefined || renderHeader !== undefined) && (
        <div className="section-head">
          {renderHeader === undefined && figureMenu}
          <div className="min-w-0 flex-1">
            {renderHeader === undefined ? header : renderHeader(figureMenu)}
          </div>
          <ResetSlot ref={setResetSlot} />
        </div>
      )}
      {error !== undefined && (
        // The page's one error line, under its first row.
        <div>
          <PanelError
            message={error.message}
            detail={error.detail ?? null}
            lastGoodTime={error.lastGoodTime}
            onRetry={error.onRetry}
          />
        </div>
      )}
      <MetricTileRow
        role="tablist"
        aria-label={label}
        aria-busy={figures.some((figure) => figure.status === "pending") || undefined}
      >
        {tiles.map(({ figure, warning }, index) => (
          <button
            data-slot="metric-tile"
            key={figure.id}
            id={tabId(figure.id)}
            type="button"
            role="tab"
            aria-selected={figure.id === selectedId}
            aria-controls={panelId}
            tabIndex={figure.id === selectedId ? 0 : -1}
            className={cn(
              METRIC_TILE_CLASS,
              "hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring active:bg-active aria-selected:bg-muted aria-selected:after:absolute aria-selected:after:inset-x-0 aria-selected:after:bottom-0 aria-selected:after:h-0.5 aria-selected:after:bg-cursor aria-selected:hover:bg-muted",
            )}
            onClick={() => onSelect(figure.id)}
            onKeyDown={handleKeyDown}
          >
            <span
              data-slot="metric-label"
              className={cn(
                METRIC_LABEL_CLASS,
                "group-aria-selected:font-medium group-aria-selected:text-foreground",
              )}
            >
              {/* The label keeps its bold width while unselected, so selecting moves nothing after it. */}
              <span
                id={labelId(figure.id)}
                data-text={figure.label}
                className="inline-grid shrink-0 after:invisible after:h-0 after:font-medium after:content-data-text"
              >
                {figure.label}
              </span>
              {/* Room right after the label for the info and warning buttons laid over it from
                  outside the list, one icon gap apart, as every label and title has them. */}
              {figure.info !== undefined && (
                <InfoAnchorSpan
                  anchor={infoAnchor(index)}
                  className="size-6 shrink-0 figure-info-anchor"
                />
              )}
              {(warning !== null || hasLabelNote(figure)) && (
                <InfoAnchorSpan
                  anchor={`${infoAnchor(index)}-warn`}
                  className="size-6 shrink-0 figure-info-anchor"
                />
              )}
              {warning !== null && <span className="sr-only">, {warning.message}</span>}
              {figure.status === "pending" && figure.hasNote === true && (
                <Skeleton className="ml-1 h-3 w-16 min-w-0" />
              )}
              {/* A change takes the value row's room, so a figure with both keeps its note here. */}
              {hasLabelNote(figure) &&
                figure.status === "measured" &&
                figure.note !== undefined && <FigureNote note={figure.note} />}
            </span>
            <FigureReading figure={figure} isStale={error !== undefined} />
            <FigureTrend figure={figure} />
          </button>
        ))}
      </MetricTileRow>
      {/* A tab list holds only tabs (ARIA 1.2), so each figure's info button follows it, laid
          over the room its label row keeps. Only the selected figure's button is a Tab stop. */}
      {tiles.map(({ figure, warning }, index) => (
        <Fragment key={figure.id}>
          {figure.info !== undefined && (
            <InfoAnchorSpan anchor={infoAnchor(index)} className="figure-info-position">
              <InfoTip label={`About ${figure.label}`} tabIndex={figure.id === selectedId ? 0 : -1}>
                {figure.info}
              </InfoTip>
            </InfoAnchorSpan>
          )}
          {warning !== null && (
            <InfoAnchorSpan anchor={`${infoAnchor(index)}-warn`} className="figure-info-position">
              <WarningTip
                message={warning.message}
                action={warning.action}
                tabIndex={figure.id === selectedId ? 0 : -1}
              />
            </InfoAnchorSpan>
          )}
        </Fragment>
      ))}
      <div
        role="tabpanel"
        id={panelId}
        aria-labelledby={labelId(selectedId)}
        className="px-5 pt-3 pb-4"
      >
        <ResetSlotProvider slot={resetSlot}>{children}</ResetSlotProvider>
      </div>
    </div>
  );
}
