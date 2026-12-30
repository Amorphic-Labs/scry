import { formatShare } from "#/components/charts/format";
import { harnessColor } from "#/components/report/report-kit";
import { HarnessMark } from "#/components/ui/harness-mark";
import { InfoTip } from "#/components/ui/info-tip";
import { TruncatedText } from "#/components/ui/truncated-text";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { Panel } from "#/components/ui/panel";
import { SkeletonRows } from "#/components/ui/skeleton";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  magnitudeColor,
} from "#/components/ui/table";
import type { PanelState } from "#/components/ui/panel";
import { MoneyCell } from "#/components/ui/money-cell";
import { useSpendBasis } from "#/lib/billing";
import { harnessName } from "#/lib/harness";
import { standingSpend } from "./standings";
import type { HarnessStanding } from "./standings";
import type { PositionStyle, WidthStyle } from "#/lib/css-var-style";

/** A share bar's width and colour, which its `w-(--w)` and `bg-(--fill)` classes read. */
interface BarStyle extends WidthStyle {
  "--fill": string;
}

interface HarnessShareProps {
  harnesses: readonly HarnessStanding[];
  state: PanelState;
  comparedName: string | null;
}

/**
 * Each harness's share of new tokens as one row, sized for ten harnesses: a bar on one 0-100%
 * scale with the compared period's share as a tick, the change in points, and its cost toward the
 * top bar's basis.
 */
export function HarnessShare({ harnesses, state, comparedName }: HarnessShareProps) {
  const total = harnesses.reduce((sum, harness) => sum + harness.newTokens, 0);
  const previousTotal = harnesses.reduce(
    (sum, harness) => sum + (harness.previous?.newTokens ?? 0),
    0,
  );
  const isCompared = comparedName !== null && previousTotal > 0;
  const basis = useSpendBasis();
  // Cost, the table's one tinted column, tints by size within it (web/DESIGN.md "Colour").
  const maxCost = Math.max(0, ...harnesses.map((harness) => standingSpend(harness, basis) ?? 0));
  return (
    <Panel
      title="Harness share"
      info={
        <InfoTip label="About harness share">
          Each harness&apos;s share of new tokens: output, uncached input and cache writes
          {isCompared ? `; the tick marks its share in the ${comparedName.toLowerCase()}` : ""}.
        </InfoTip>
      }
      sub="of new tokens"
      state={state}
      skeleton={
        <div aria-hidden="true">
          <div className="h-8" />
          <SkeletonRows rows={2} />
        </div>
      }
      body="flush"
      emptySize="compact"
    >
      <Table aria-label="Harness share of new tokens" density="responsive">
        <TableHeader>
          <TableRow>
            <TableHead className="@max-[23rem]:w-full">Harness</TableHead>
            <TableHead isFill className="@max-[23rem]:hidden">
              <span className="sr-only">Share bar</span>
            </TableHead>
            <TableHead variant="numeric">Share</TableHead>
            {isCompared && <TableHead variant="numeric">Change</TableHead>}
            <TableHead variant="numeric">Cost</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {harnesses.map((harness) => {
            const share = total === 0 ? 0 : harness.newTokens / total;
            const before = isCompared ? (harness.previous?.newTokens ?? 0) / previousTotal : null;
            const points = before === null ? null : (share - before) * 100;
            const bar: BarStyle = {
              "--w": `${String(share * 100)}%`,
              "--fill": harnessColor(harness.harness),
            };
            const tick: PositionStyle = { "--x": `${String((before ?? 0) * 100)}%` };
            return (
              <TableRow key={harness.harness}>
                <TableCell className="@max-[23rem]:max-w-0">
                  <span className="flex min-w-0 items-center gap-1.5">
                    <HarnessMark harness={harness.harness} />
                    <span className="truncate">{harnessName(harness.harness)}</span>
                  </span>
                </TableCell>
                {/* oxlint-disable-next-line jsx-a11y/control-has-associated-label -- a drawn cell: its share and change read in the cells beside it */}
                <TableCell variant="chart" className="@max-[23rem]:hidden">
                  <TruncatedText
                    className="relative block h-3 overflow-visible"
                    tip={
                      <>
                        <CardTitle>{harnessName(harness.harness)}</CardTitle>
                        <CardRow name="Share of new tokens">{formatShare(share)}</CardRow>
                        {before !== null && (
                          <CardRow name={`${comparedName ?? "Before"}, the tick`}>
                            {formatShare(before)}
                          </CardRow>
                        )}
                      </>
                    }
                  >
                    <span aria-hidden="true" className="relative block h-3">
                      <span className="absolute inset-x-0 inset-y-0.5 bg-muted" />
                      <span
                        className="absolute inset-y-0.5 left-0 w-(--w) bg-(--fill)"
                        style={bar}
                      />
                      {before !== null && (
                        <span
                          className="absolute -inset-y-0.5 left-(--x) w-0.5 -translate-x-1/2 bg-foreground"
                          style={tick}
                        />
                      )}
                    </span>
                  </TruncatedText>
                </TableCell>
                <TableCell variant="numeric">{formatShare(share)}</TableCell>
                {isCompared && (
                  <TableCell variant="numeric" tone="muted">
                    {points === null || Math.abs(points) < 0.5
                      ? "flat"
                      : `${points > 0 ? "+" : "−"}${Math.abs(points).toFixed(0)} pts`}
                    {before !== null && (
                      <span className="sr-only">, {formatShare(before)} before</span>
                    )}
                  </TableCell>
                )}
                <TableCell
                  variant="numeric"
                  tint={magnitudeColor(standingSpend(harness, basis), maxCost)}
                >
                  {harness.amounts === null ? (
                    <span className="text-muted-foreground">Unpriced</span>
                  ) : (
                    <MoneyCell amounts={harness.amounts} />
                  )}
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
    </Panel>
  );
}
