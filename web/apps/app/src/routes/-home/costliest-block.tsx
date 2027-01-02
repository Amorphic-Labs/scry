import { folderName } from "#/lib/folder-name";
import { modelName } from "#/lib/model-name";
import type { CostliestSessionsOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import type { CSSProperties } from "react";
import { useState } from "react";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import { Link } from "@tanstack/react-router";
import { NO_VALUE, formatShare } from "#/components/charts/format";
import { cn } from "cn";
import { HarnessMark } from "#/components/ui/harness-mark";
import { MoneyFigure } from "#/components/ui/money-cell";
import { Panel } from "#/components/ui/panel";
import { HeadedSkeleton } from "#/components/headed-skeleton";
import { CardDivider, CardRow, CardTitle } from "#/components/ui/hover-card";
import { MoneySplit } from "#/components/ui/money-split";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { TruncatedText } from "#/components/ui/truncated-text";
import { ROW_LINK_SELECTOR } from "#/components/ui/table";
import { CostCompositionBar } from "#/components/viz/cost-composition-bar";
import { basisAmount, dollarAmounts, spendText, useSpendBasis } from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { useIsBelow } from "#/lib/breakpoints";
import { useHasShown } from "#/lib/has-shown";
import { useImportingMessage } from "#/lib/history-import";
import { queryPanelState } from "#/lib/query-panel-state";
import type { TimeWindow } from "#/lib/time-range";
import { SessionName } from "#/components/session-name";
import { SpendAmount } from "#/components/spend-amount";
import { rankedName } from "#/lib/session-name";
import { Swatch } from "#/components/ui/swatch";
import {
  figureAnswer,
  costliestSessionsOptions,
  rankingWindow,
} from "#/routes/usage/-components/usage-queries";
import { billingAmounts } from "#/routes/usage/-components/usage-data";
import { HOME_SESSION_ROW_COUNT, useHomeFigures } from "./home-queries";

/** A row's bar width, which its `w-(--w)` class reads. */
interface ShareStyle extends CSSProperties {
  "--w": string;
}

interface CostliestBlockProps {
  timeWindow: TimeWindow;
  nowMs: number;
  timeZone: string | undefined;
}

type CostliestTree = CostliestSessionsOutput["items"][number];

/**
 * The session trees that cost the most in the range toward the top bar's basis, each split into
 * its own and its children's part.
 */
export function CostliestBlock({ timeWindow, nowMs, timeZone }: CostliestBlockProps) {
  const basis = useSpendBasis();
  const isNarrow = useIsBelow("lg");
  const [ref, hasShown] = useHasShown();
  const figures = useHomeFigures(timeWindow, nowMs, timeZone);
  const rankings = rankingWindow(figures, timeZone);
  const trees = useQuery({
    ...costliestSessionsOptions(timeWindow, nowMs, basis, rankings, HOME_SESSION_ROW_COUNT),
    enabled: (!isNarrow || hasShown) && (timeZone === undefined || rankings !== undefined),
  });
  const importing = useImportingMessage();
  const rows = trees.data?.data.items ?? null;
  const spend = figures.data && figureAnswer(figures.data.data, "spend").current.total;
  const total = spend && basisAmount(billingAmounts(spend), basis);
  const amounts =
    rows?.map((row) => basisAmount(dollarAmounts(row.cost_estimated_nano_usd), basis)) ?? [];
  const top = amounts.slice(0, 3).reduce((sum, amount) => sum + amount, 0);
  // A rolling range's list and total refresh one after the other, which would flicker the share.
  const hasShare =
    timeWindow.range.kind === "absolute" &&
    !trees.isPlaceholderData &&
    !figures.isPlaceholderData &&
    amounts.length >= 3 &&
    total !== undefined &&
    total >= top &&
    top > 0;
  return (
    <Panel
      ref={ref}
      title="Costliest sessions"
      {...(hasShare ? { sub: `Top 3 account for ${formatShare(top / total)}` } : {})}
      state={queryPanelState(
        trees,
        rows !== null && rows.length === 0 ? (importing ?? "No spend in this range") : null,
      )}
      emptySize="compact"
      skeleton={<HeadedSkeleton rows={HOME_SESSION_ROW_COUNT} />}
      body="flush"
    >
      {rows !== null && (
        <>
          <div className="head-rule flex h-8 items-center gap-2 bg-title-row px-5 text-xs text-muted-foreground">
            <span className="mr-auto">Session</span>
            <span className="inline-flex items-center gap-1.5">
              <Swatch color="var(--neutral-2)" />
              Own
            </span>
            <span className="inline-flex items-center gap-1.5">
              <Swatch color="var(--neutral-4)" />
              Subagents
            </span>
            <span className="w-20 text-right">Spend</span>
          </div>
          <ol>
            {rows.map((row, rank) => (
              <CostliestRow
                // Keyed by rank: a newly picked basis's trees fill the same rows in place, so
                // the basis's switch reorders no row (a moved row counts as a layout shift).
                // oxlint-disable-next-line react/no-array-index-key -- a rank is the row's identity here
                key={rank}
                row={row}
                basis={basis}
                max={Math.max(...amounts)}
              />
            ))}
          </ol>
        </>
      )}
    </Panel>
  );
}

/**
 * One tree on one line: its whole tree's spend, ranked by a bar of its root's own part against its
 * children's in `basis`; its split by billing kind and the tree's facts open on hover or focus, and are read after the link.
 */
function CostliestRow({
  row,
  basis,
  max,
}: {
  row: CostliestTree;
  basis: SpendBasis;
  /** The top tree's amount, the length every row's bar ranks against. */
  max: number;
}) {
  const { tree } = row;
  const [openId, setOpenId] = useState<string | null>(null);
  const isOpen = openId === row.session_id;
  const whole = dollarAmounts(row.cost_estimated_nano_usd);
  const wholeAmount = basisAmount(whole, basis);
  const own =
    tree === null ? null : basisAmount(dollarAmounts(tree.own_cost_estimated_nano_usd), basis);
  const given = rankedName(row);
  const title = given ?? (row.cwd === null ? modelName(row.model) : folderName(row.cwd));
  const name = <SessionName isPrompt={row.first_prompt !== null}>{title}</SessionName>;
  // The tree's facts as the shared hover card's rows (web/DESIGN.md "Hover cards"): its money per
  // billing kind, then its children, context peak and cache rebuild.
  const facts = tree !== null && (
    <>
      <MoneySplit amounts={whole} />
      <CardDivider>
        <CardRow name={tree.child_session_count === 1 ? "Child" : "Children"}>
          {tree.child_session_count.toLocaleString()}
        </CardRow>
        <CardRow name="Context peak">
          {tree.context_peak_tokens === null ||
          tree.context_window_tokens === null ||
          tree.context_window_tokens === 0
            ? NO_VALUE
            : formatShare(tree.context_peak_tokens / tree.context_window_tokens)}
        </CardRow>
        <CardRow name="Cache rebuild, at most">
          {spendText(dollarAmounts(tree.cache_rebuild_nano_usd), basis)}
        </CardRow>
      </CardDivider>
    </>
  );
  const ownRows = own !== null && wholeAmount > 0 && (
    <>
      <CardRow name="Own">
        <MoneyFigure kind={basis} dollars={own} />
      </CardRow>
      <CardRow name="Subagents">
        <MoneyFigure kind={basis} dollars={Math.max(0, wholeAmount - own)} />
      </CardRow>
    </>
  );
  // Ranked: the bar's length is the tree's share of the costliest one.
  const share: ShareStyle = { "--w": `${String(max > 0 ? (wholeAmount / max) * 100 : 0)}%` };
  const bar = (
    <span className="flex h-2 w-full items-center">
      {own !== null && wholeAmount > 0 && (
        <span className="flex w-(--w)" style={share}>
          <CostCompositionBar own={own}>{Math.max(0, wholeAmount - own)}</CostCompositionBar>
        </span>
      )}
    </span>
  );
  return (
    <li className="row-rule text-sm">
      {/* The stretched link and its hover target end at the summary, above the details. */}
      {/* oxlint-disable-next-line jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions -- the link handles keyboard navigation */}
      <div
        className={cn(
          "relative flex h-8 items-center gap-2 px-5 pointer-coarse:h-11",
          !row.is_deleted && "cursor-pointer hover:bg-accent",
        )}
        // The bar's cell sits above the link, so a click on it passes on to the link.
        onClick={(event) => {
          if (event.target instanceof Element && event.target.closest("a,button") === null) {
            event.currentTarget.querySelector<HTMLElement>(ROW_LINK_SELECTOR)?.click();
          }
        }}
      >
        {facts !== false && (
          <button
            type="button"
            aria-expanded={isOpen}
            aria-label={`Cost details for ${title}`}
            className="relative z-1 -ml-2 inline-flex size-8 pressable items-center justify-center text-muted-foreground hover:text-foreground pointer-coarse:size-11"
            onClick={() => setOpenId(isOpen ? null : row.session_id)}
          >
            <ChevronRightIcon
              className={isOpen ? "size-4 rotate-90" : "size-4"}
              aria-hidden="true"
            />
          </button>
        )}
        <HarnessMark harness={row.harness} />
        {row.is_deleted ? (
          <TruncatedText className="flex-1 shrink text-muted-foreground">{name}</TruncatedText>
        ) : (
          <TruncatedText
            render={
              <Link from="/" to="/sessions/$sessionId" params={{ sessionId: row.session_id }} />
            }
            variant="row-link"
            className="flex-1 shrink"
            {...(given === null ? { tip: row.session_id } : {})}
          >
            {name}
          </TruncatedText>
        )}
        {!isOpen && facts !== false && <div className="sr-only">{facts}</div>}
        {/* The card opens beside the bar's cell, in the row's own line, so it covers no row below
          or above it. */}
        {facts === false ? (
          <span className="w-16 shrink-0 max-sm:w-8" />
        ) : (
          <Tooltip>
            <TooltipTrigger
              render={
                <span className="relative z-1 flex h-full w-16 shrink-0 items-center max-sm:w-8" />
              }
            >
              {bar}
            </TooltipTrigger>
            <TooltipContent side="right">
              <CardTitle>{name}</CardTitle>
              {facts}
              <CardDivider>{ownRows}</CardDivider>
            </TooltipContent>
          </Tooltip>
        )}
        {/* One width for any basis, as wide as its widest single figure ("≈$1,234.56"), so the
          basis switch moves neither the bar nor the title. */}
        <span className="w-20 shrink-0 text-right text-xs whitespace-nowrap tabular-nums">
          <SpendAmount
            cost={row.cost_estimated_nano_usd}
            unpricedLineCount={row.unpriced_line_count}
          />
        </span>
      </div>
      {isOpen && facts !== false && (
        <div className="mx-5 border-t border-line py-3 pl-8 text-xs tabular-nums max-sm:pl-0">
          {facts}
          <CardDivider>{ownRows}</CardDivider>
        </div>
      )}
    </li>
  );
}
