import { CardNote } from "#/components/ui/hover-card";
import { MoneySplit } from "#/components/ui/money-split";
import { MoneyCell } from "#/components/ui/money-cell";
import { BILLING_NAMES, billingSplit } from "#/lib/billing";
import { MoneyTooltip } from "./money-tooltip";
import type { AttributedCost } from "./tool-rows";

/** Coverage counts actual usage lines; one model call can supply several lines. */
export function attributedCostCoverage(cost: AttributedCost): string {
  const coverage = `${cost.pricedLineCount} priced usage lines; ${cost.unpricedLineCount} unpriced usage lines.`;
  if (cost.unpricedLineCount === 0) return coverage;
  const kinds = [...cost.unpricedKinds].map((kind) => BILLING_NAMES[kind]).join(", ");
  return `${coverage} ${cost.amounts === null ? "No price available" : "Partial priced subtotal"}; missing prices under ${kinds}.`;
}

interface AttributedCostTextProps {
  cost: AttributedCost;
  rowFocus: "opens" | "defers";
}

/** Known attributed subtotal with explicit usage-line price coverage. */
export function AttributedCostText({ cost, rowFocus }: AttributedCostTextProps) {
  const coverage = attributedCostCoverage(cost);
  return (
    <MoneyTooltip
      shown={
        cost.amounts === null ? (
          "No price"
        ) : (
          <>
            <MoneyCell amounts={cost.amounts} />
            {cost.unpricedLineCount > 0 && " · partial"}
          </>
        )
      }
      label={[...(cost.amounts === null ? [] : [billingSplit(cost.amounts)]), coverage].join(" ")}
      content={
        <>
          {cost.amounts !== null && <MoneySplit amounts={cost.amounts} />}
          <CardNote>{coverage}</CardNote>
        </>
      }
      rowFocus={rowFocus === "opens" ? { effect: "opens", neighbour: null } : { effect: "defers" }}
    />
  );
}
