import {
  BILLING_KINDS,
  BILLING_NAMES,
  MONEY_KIND_OF,
  SPEND_BASIS_LONG_NAMES,
  basisAmount,
  isSpentKind,
  spentOf,
} from "#/lib/billing";
import type { BillingAmounts } from "#/lib/billing";
import { CardDivider, CardRow, CardTitle } from "./hover-card";
import { MoneyFigure } from "./money-cell";

/** A period's spend: its name, such as "This range", and its amount per billing kind, in dollars. */
export interface PeriodSpend {
  readonly name: string;
  readonly amounts: BillingAmounts;
}

/** The page's range, as a split beside a compared period names it. */
export const RANGE_NAME = "This range";

interface MoneySplitProps {
  /** The card's title, such as "Estimate"; the page's range when a period is compared. */
  name?: string;
  amounts: BillingAmounts;
  previous?: PeriodSpend | null;
}

/**
 * A spend's split by billing kind as card rows: a row per kind it has, named for the kind, its
 * figure with the kind's prefix (`$`, `≈$`, `?$`); under a hairline, the money spent when two
 * kinds make it up and the total at API prices when two or more kinds do. A compared period
 * follows under a hairline.
 * A spend of nothing is one $0.00 row, since there the zero is the point.
 */
export function MoneySplit({ name, amounts, previous = null }: MoneySplitProps) {
  const title = name ?? (previous === null ? undefined : RANGE_NAME);
  return (
    <div>
      {title !== undefined && <CardTitle>{title}</CardTitle>}
      <MoneyRows amounts={amounts} />
      {previous !== null && (
        <CardDivider>
          <CardTitle>{previous.name}</CardTitle>
          <MoneyRows amounts={previous.amounts} />
        </CardDivider>
      )}
    </div>
  );
}

function MoneyRows({ amounts }: { amounts: BillingAmounts }) {
  const kinds = BILLING_KINDS.filter((kind) => amounts[kind] !== 0);
  const spentKinds = kinds.filter(isSpentKind);
  if (kinds.length === 0) {
    return (
      <CardRow name="Spent">
        <MoneyFigure kind="spent" dollars={0} />
      </CardRow>
    );
  }
  return (
    <>
      {kinds.map((kind) => (
        <CardRow key={kind} name={BILLING_NAMES[kind]}>
          <MoneyFigure kind={MONEY_KIND_OF[kind]} dollars={amounts[kind]} />
        </CardRow>
      ))}
      {kinds.length > 1 && (
        <CardDivider>
          {spentKinds.length > 1 && (
            <CardRow name={SPEND_BASIS_LONG_NAMES.spent}>
              <MoneyFigure kind="spent" dollars={spentOf(amounts)} />
            </CardRow>
          )}
          <CardRow name={SPEND_BASIS_LONG_NAMES.total}>
            <MoneyFigure kind="total" dollars={basisAmount(amounts, "total")} />
          </CardRow>
        </CardDivider>
      )}
    </>
  );
}
