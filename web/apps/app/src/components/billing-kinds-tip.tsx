import { InfoTip } from "#/components/ui/info-tip";
import { BILLING_KINDS, BILLING_NAMES, BILLING_UNKNOWN_REASON } from "#/lib/billing";
import type { BillingKind } from "#/lib/billing";

/** What each billing kind means, as the Cost column's info button says it. */
const BILLING_MEANINGS = {
  metered:
    "Billed per token: an Anthropic API key, a Console login, Bedrock, Vertex, an OpenAI API " +
    "key or a usage-based ChatGPT plan.",
  overflow: "Billed past a plan's limit.",
  included: "Covered by a plan: its value at API prices, an estimate, not money spent.",
  unknown: BILLING_UNKNOWN_REASON,
} as const satisfies Record<BillingKind, string>;

/**
 * The info button of a Cost column's header, which says which money the cell shows and defines
 * the four billing kinds a spend's split names, "Billing unknown" included.
 */
export function BillingKindsTip() {
  return (
    <InfoTip label="About spend">
      <p>
        The cell shows the top bar's cost basis: Total adds every kind at API prices; Spent is API
        plus Extra usage; Plan value is plan usage at API prices.
      </p>
      {BILLING_KINDS.map((kind) => (
        <p key={kind}>
          <span className="text-popover-foreground">{BILLING_NAMES[kind]}:</span>{" "}
          {BILLING_MEANINGS[kind]}
        </p>
      ))}
    </InfoTip>
  );
}
