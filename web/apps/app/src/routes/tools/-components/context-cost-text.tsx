import { CardNote } from "#/components/ui/hover-card";
import { MoneySplit } from "#/components/ui/money-split";
import { MoneyCell } from "#/components/ui/money-cell";
import { BILLING_KINDS, BILLING_NAMES, billingSplit } from "#/lib/billing";
import { attributedCostCoverage } from "./attributed-cost-text";
import { MoneyTooltip } from "./money-tooltip";
import type { ToolRow } from "./tool-rows";

/** What the result-context estimate counts and which output cost it cannot supply. */
export const CONTEXT_COST_NOTE =
  "Est. cost: each result's tokens at the rate of the model call that read them first, then of each later call that carried them until the context shrank. It leaves out the output tokens of the calls' arguments.";

/** Parsed programs share enclosing calls' estimates; neither occurrence nor exclusive cost is proved. */
export const SHARED_CONTEXT_COST_NOTE = `Shared result context cost belongs to enclosing calls containing the parsed program. Calls can overlap across programs; do not sum those groups. Parsed structure does not prove execution or exclusive attribution. ${CONTEXT_COST_NOTE}`;

interface ContextCostTextProps {
  cost: NonNullable<ToolRow["contextCost"]>;
  attributed: ToolRow["attributed"];
  note: string;
}

/** Priced dollars with their billing split, or No price; unpriced kinds remain explicit. */
export function ContextCostText({ cost, attributed, note }: ContextCostTextProps) {
  const unpriced = BILLING_KINDS.filter((kind) => cost.unpricedKinds.has(kind));
  const notes = [
    ...(unpriced.length === 0
      ? []
      : [
          `A model with no price read results under ${unpriced.map((kind) => BILLING_NAMES[kind]).join(", ")}.`,
        ]),
    note,
  ];
  return (
    <MoneyTooltip
      shown={cost.amounts === null ? "No price" : <MoneyCell amounts={cost.amounts} />}
      label={[...(cost.amounts === null ? [] : [billingSplit(cost.amounts)]), ...notes].join(" ")}
      content={
        <>
          {cost.amounts !== null && <MoneySplit name="Est. cost" amounts={cost.amounts} />}
          {notes.map((message) => (
            <CardNote key={message}>{message}</CardNote>
          ))}
        </>
      }
      rowFocus={{
        effect: "opens",
        neighbour:
          attributed === null ? null : (
            <>
              {attributed.amounts !== null && (
                <MoneySplit name="Attributed" amounts={attributed.amounts} />
              )}
              <CardNote>{attributedCostCoverage(attributed)}</CardNote>
            </>
          ),
      }}
    />
  );
}
